use super::{Sample, ScrollMatchOutcome, WHEEL_INTERVAL};
use bs_core::{IntPoint, IntRect};
use std::time::{Duration, Instant};

// A late initial render must not get a second impulse just because several
// unchanged frames have been sampled since the first dispatch.
pub(super) const FIRST_RESPONSE: Duration = Duration::from_millis(320);
const PARK_DELAY: Duration = Duration::from_millis(32);
// Keep the last part of bottom confirmation passive. Repeated impulses
// throughout the whole window can stack up behind a slow compositor.
const BOTTOM_WINDOW: Duration = Duration::from_millis(1000);
// A settled animation can already have supplied quiet samples before the
// next wheel. Count at most 80 ms so a 900 ms delayed response still wins.
const MAX_SETTLED_CREDIT: Duration = Duration::from_millis(80);
const QUIET: Duration = Duration::from_millis(105);
const RECOVERY_QUIET: Duration = Duration::from_millis(60);
const MAX_SETTLE: Duration = Duration::from_millis(480);
const MAX_CORRECTIONS: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Method {
    Posted,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Wait,
    Wheel(IntPoint, Method, i32),
    Bottom,
    Unavailable,
    Gap,
    Manual,
}

/// The matcher reports coordinates relative to the capture. A confirmed
/// scroll pane must also constrain retries and probes after a manual scroll.
pub(super) fn target_area(region: IntRect, viewport: Option<IntRect>) -> IntRect {
    let Some(viewport) = viewport else {
        return region;
    };
    let absolute = IntRect::new(
        region.x.saturating_add(viewport.x),
        region.y.saturating_add(viewport.y),
        viewport.width,
        viewport.height,
    );
    region.intersect(absolute).unwrap_or_default()
}

pub(super) fn targets(
    region: IntRect,
    pointer: Option<IntPoint>,
    blocked: &[IntRect],
) -> Vec<IntPoint> {
    if region.is_empty() {
        return Vec::new();
    }
    let grid = [
        (4, 4),
        (2, 4),
        (6, 4),
        (4, 2),
        (4, 6),
        // Probe side panes and short top/bottom panes missed by the central grid.
        (1, 4),
        (7, 4),
        (4, 1),
        (4, 7),
        (2, 2),
        (6, 2),
        (2, 6),
        (6, 6),
        (1, 2),
        (7, 2),
        (1, 6),
        (7, 6),
    ]
    .map(|(x, y)| {
        IntPoint::new(
            region.x + region.width * x / 8,
            region.y + region.height * y / 8,
        )
    });
    let mut targets = Vec::new();
    for p in pointer.into_iter().chain(grid) {
        if region.contains(p) && !blocked.iter().any(|r| r.contains(p)) && !targets.contains(&p) {
            targets.push(p);
        }
    }
    targets
}

#[derive(Default)]
struct Observation {
    sampled: Option<Instant>,
    matched: bool,
    reversed: bool,
    first_motion: Option<Instant>,
    last_motion: Option<Instant>,
    stationary_since: Option<Instant>,
}

struct Dispatch {
    point: IntPoint,
    at: Instant,
    position: u32,
    recovery: bool,
    observation: Observation,
}

pub(super) struct WheelCycle {
    targets: Vec<IntPoint>,
    target: usize,
    method: Method,
    initial_method: Method,
    pane: Option<IntRect>,
    pending: Option<Dispatch>,
    park_until: Option<Instant>,
    delta: i32,
    successful: bool,
    retried_unconfirmed: bool,
    quiet_since: Option<Instant>,
    corrections: u8,
    furthest: u32,
}

impl WheelCycle {
    pub(super) fn new(targets: Vec<IntPoint>) -> Self {
        Self::with_initial_method(targets, Method::Posted)
    }

    pub(super) fn with_initial_method(targets: Vec<IntPoint>, method: Method) -> Self {
        Self {
            targets,
            target: 0,
            method,
            initial_method: method,
            pane: None,
            pending: None,
            park_until: None,
            delta: 120,
            successful: false,
            retried_unconfirmed: false,
            quiet_since: None,
            corrections: 0,
            furthest: 0,
        }
    }

    // A narrow pane may contain none of the original grid points. Keep a
    // working point first and rebuild the remaining probes inside the pane.
    pub(super) fn constrain_to(&mut self, area: IntRect, blocked: &[IntRect]) {
        if self.pane == Some(area) {
            return;
        }
        let current = self.targets.get(self.target).copied();
        self.targets = targets(area, current, blocked);
        self.target = 0;
        self.pane = Some(area);
    }

    pub(super) fn parked(&mut self, now: Instant) {
        // The planned wheel was not sent. Ignore hover frames until the
        // host returns through the message pump and rechecks ownership.
        self.pending = None;
        self.park_until = Some(now + PARK_DELAY);
    }

    // The host must use the same dispatch boundary as the wheel state.
    pub(super) fn observe_frame(&mut self, frame: super::Observation) -> bool {
        self.observe(frame.present_at, frame.sample)
    }

    pub(super) fn observe(&mut self, at: Instant, sample: Sample) -> bool {
        let Some(sent) = &mut self.pending else {
            return false;
        };
        if at < sent.at {
            return false;
        }
        sent.observation.sampled = Some(at);
        let motion = matches!(
            sample,
            Sample::Reverse
                | Sample::AlreadyCaptured
                | Sample::Frame(ScrollMatchOutcome::Matched { .. })
        );
        sent.observation.matched |= motion;
        sent.observation.reversed |= matches!(sample, Sample::Reverse);
        if motion || matches!(sample, Sample::Frame(ScrollMatchOutcome::NoOverlap)) {
            sent.observation.first_motion.get_or_insert(at);
            sent.observation.last_motion = Some(at);
            sent.observation.stationary_since = None;
        } else {
            sent.observation.stationary_since.get_or_insert(at);
        }
        true
    }

    pub(super) fn advance(
        &mut self,
        now: Instant,
        position: u32,
        viewport: u32,
        gap: bool,
    ) -> Action {
        if self.park_until.is_some_and(|until| now < until) {
            return Action::Wait;
        }
        self.park_until = None;
        let mut recover = false;
        if let Some(sent) = &self.pending {
            let Some(sampled) = sent.observation.sampled else {
                return Action::Wait;
            };
            if sent.observation.reversed && !sent.recovery {
                return if gap { Action::Gap } else { Action::Manual };
            }
            let advance = position.saturating_sub(sent.position);
            // Measure quiet time in captured frames. UI or matcher latency
            // alone is not evidence that the compositor has come to rest.
            if let Some(last) = sent.observation.last_motion {
                let quiet = if gap || sent.recovery {
                    RECOVERY_QUIET
                } else {
                    QUIET
                };
                // Late first motion must still be given time to settle.
                let first = sent.observation.first_motion.unwrap_or(sent.at);
                let deadline = (sent.at + MAX_SETTLE).max(first + QUIET);
                if now < deadline && sampled < last + quiet {
                    return Action::Wait;
                }
            }
            // A transient gap can settle without proving that the wheel worked.
            // In that case both the quiet and response windows must expire.
            if !sent.observation.matched && (!gap || sent.observation.last_motion.is_none()) {
                let delay = if self.successful && !sent.recovery {
                    WHEEL_INTERVAL
                } else if self.target == 0 || self.initial_method == Method::System || sent.recovery
                {
                    FIRST_RESPONSE
                } else {
                    Duration::from_millis(112)
                };
                if now < sent.at + delay || sampled < sent.at + delay {
                    return Action::Wait;
                }
            }
            // Cap successful bursts as well as stationary probes. An immediate
            // repaint can settle well before the next safe wheel interval.
            if (sent.observation.matched || gap) && now < sent.at + WHEEL_INTERVAL {
                return Action::Wait;
            }
            if self.targets.get(self.target) != Some(&sent.point) {
                // The old impulse has settled, but its success proves nothing
                // about a newly selected center. Do not reverse on a new pane.
                if gap {
                    return Action::Gap;
                }
                self.successful = false;
                self.retried_unconfirmed = false;
                self.quiet_since = None;
                self.method = self.initial_method;
            } else if gap {
                self.quiet_since = None;
                if self.corrections >= MAX_CORRECTIONS {
                    return Action::Gap;
                }
                self.corrections += 1;
                self.furthest = self.furthest.max(position);
                self.delta = (self.delta / 2).max(30);
                recover = true;
            } else if sent.observation.matched {
                self.successful = true;
                self.quiet_since = sent
                    .observation
                    .stationary_since
                    .map(|at| at.max(now - MAX_SETTLED_CREDIT));
                if !sent.recovery && position > self.furthest {
                    self.corrections = 0;
                    self.furthest = position;
                }
                if !sent.recovery {
                    let next =
                        bs_capture::adjusted_wheel_delta(self.delta, advance, viewport, false);
                    // A small animation tail must not train the next impulse
                    // up to several notches. Scale large jumps toward half a pane.
                    self.delta = if u64::from(advance) * 5 > u64::from(viewport) * 3 {
                        (i64::from(self.delta) * i64::from(viewport) / (2 * i64::from(advance)))
                            .clamp(30, i64::from(next)) as i32
                    } else {
                        next.min(120)
                    };
                }
            } else if !self.successful
                && self.method == Method::System
                && self.pane.is_some()
                && advance > 0
                && !self.retried_unconfirmed
            {
                // A capture straddling SendInput may contain the first movement.
                // Retry this point once without crediting pre-dispatch pixels.
                self.retried_unconfirmed = true;
            } else if self.successful {
                // Anchor the window once. Delay in sampling or painting
                // must not push probes into the passive half.
                let since = *self.quiet_since.get_or_insert(sent.at);
                if sampled >= since + BOTTOM_WINDOW && now >= since + BOTTOM_WINDOW {
                    return Action::Bottom;
                }
                if now >= since + BOTTOM_WINDOW / 2 {
                    return Action::Wait;
                }
            } else {
                self.next_method();
            }
        } else if gap {
            // A discontinuity predating the first dispatch has no known target.
            return Action::Gap;
        }
        let Some(&point) = self.targets.get(self.target) else {
            return Action::Unavailable;
        };
        self.pending = Some(Dispatch {
            point,
            at: now,
            position,
            recovery: recover,
            observation: Observation::default(),
        });
        Action::Wheel(
            point,
            self.method,
            if recover { self.delta } else { -self.delta },
        )
    }

    pub(super) fn next_method(&mut self) {
        self.pending = None;
        self.successful = false;
        self.retried_unconfirmed = false;
        self.quiet_since = None;
        self.delta = 120;
        match self.method {
            Method::Posted => self.method = Method::System,
            Method::System => {
                self.target += 1;
                self.method = self.initial_method;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::SAMPLE_INTERVAL;
    use super::*;

    const POINT: IntPoint = IntPoint::new(180, 260);
    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }
    fn progress(dy: u32) -> Sample {
        Sample::Frame(ScrollMatchOutcome::Matched {
            shift_px: dy,
            seam_in_prev: 280,
            seam_in_next: 280 - dy,
            score: 1.,
        })
    }
    fn wheel(delta: i32) -> Action {
        Action::Wheel(POINT, Method::Posted, delta)
    }

    fn system(delta: i32) -> Action {
        Action::Wheel(POINT, Method::System, delta)
    }

    #[test]
    fn browser_skips_posts_even_on_a_late_second_pane_and_keeps_it() {
        let sidebar = IntPoint::new(20, 120);
        let mut driver = WheelCycle::with_initial_method(vec![sidebar, POINT], Method::System);
        let start = Instant::now();
        assert_eq!(
            driver.advance(start, 400, 400, false),
            Action::Wheel(sidebar, Method::System, -120)
        );
        driver.observe(at(start, 300), Sample::Unchanged);
        let sent = start + FIRST_RESPONSE;
        assert_eq!(driver.advance(sent, 400, 400, false), Action::Wait);
        driver.observe(sent, Sample::Unchanged);
        assert_eq!(driver.advance(sent, 400, 400, false), system(-120));
        driver.observe(at(sent, 160), Sample::Unchanged);
        assert_eq!(driver.advance(at(sent, 200), 400, 400, false), Action::Wait);
        driver.observe(at(sent, 220), progress(90));
        driver.constrain_to(IntRect::new(115, 120, 130, 400), &[]);
        driver.observe(at(sent, 325), Sample::Unchanged);
        assert_eq!(driver.advance(at(sent, 325), 490, 400, false), system(-120));
    }

    #[test]
    fn a_newly_confirmed_narrow_pane_gets_its_own_grid_without_losing_settle_time() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), system(-120));
        driver.observe(at(start, 60), progress(80));
        let pane = IntRect::new(390, 30, 20, 360);
        driver.constrain_to(pane, &[]);
        assert_eq!(
            driver.advance(at(start, 100), 480, 360, false),
            Action::Wait
        );
        driver.observe(at(start, 165), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 165), 480, 360, false),
            Action::Wheel(IntPoint::new(400, 210), Method::System, -120)
        );
        driver.observe(at(start, 465), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 485), 480, 360, false),
            Action::Wait
        );
        driver.observe(at(start, 485), Sample::Unchanged);
        let side = Action::Wheel(IntPoint::new(395, 210), Method::System, -120);
        assert_eq!(driver.advance(at(start, 485), 480, 360, false), side);
        driver.observe(at(start, 530), progress(80));
        driver.observe(at(start, 635), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 635), 560, 360, false), side);
        assert!(driver.targets.iter().all(|&p| pane.contains(p)));
    }

    #[test]
    fn transient_gap_cannot_spend_the_first_response_window() {
        let mut driver =
            WheelCycle::with_initial_method(vec![POINT, IntPoint::new(10, 20)], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), system(-120));
        driver.observe(at(start, 16), Sample::Frame(ScrollMatchOutcome::NoOverlap));
        driver.observe(
            at(start, 128),
            Sample::Frame(ScrollMatchOutcome::Stationary),
        );
        assert_eq!(
            driver.advance(at(start, 128), 400, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 219), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 219), 400, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 220), progress(90));
        driver.observe(at(start, 279), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 279), 490, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 280), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 280), 490, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 325), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 325), 490, 400, false),
            system(-120)
        );
    }

    #[test]
    fn draining_manual_height_cannot_verify_an_ignored_post() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 742, 742, false), wheel(-120));
        driver.observe(start - SAMPLE_INTERVAL, progress(72));
        driver.constrain_to(IntRect::new(100, 115, 561, 377), &[]);
        for ms in [16, 128, 319] {
            driver.observe(at(start, ms), Sample::Unchanged);
            assert_eq!(driver.advance(at(start, ms), 814, 377, false), Action::Wait);
        }
        assert_eq!(
            driver.advance(start + FIRST_RESPONSE, 814, 377, false),
            Action::Wait
        );
        driver.observe(start + FIRST_RESPONSE, Sample::Unchanged);
        assert_eq!(
            driver.advance(start + FIRST_RESPONSE, 814, 377, false),
            system(-120)
        );
        assert!(!driver.successful);
        driver.observe(at(start, 380), progress(90));
        driver.observe(at(start, 485), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 485), 904, 377, false),
            system(-120)
        );
        assert!(driver.successful);
    }

    #[test]
    fn a_capture_straddling_dispatch_does_not_displace_the_working_point() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 742, 742, false), system(-120));
        driver.observe(start - SAMPLE_INTERVAL, progress(72));
        driver.constrain_to(IntRect::new(100, 115, 561, 377), &[]);
        assert_eq!(
            driver.advance(at(start, 100), 814, 377, false),
            Action::Wait
        );
        driver.observe(at(start, 240), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 240), 814, 377, false),
            Action::Wait
        );
        assert_eq!(
            driver.advance(start + FIRST_RESPONSE, 814, 377, false),
            Action::Wait
        );
        driver.observe(start + FIRST_RESPONSE, Sample::Unchanged);
        assert_eq!(
            driver.advance(start + FIRST_RESPONSE, 814, 377, false),
            system(-120)
        );
        assert!(!driver.successful);
        driver.observe(at(start, 360), Sample::Unchanged);
        assert_eq!(
            driver.advance(start + FIRST_RESPONSE * 2, 886, 377, false),
            Action::Wait
        );
        driver.observe(start + FIRST_RESPONSE * 2, Sample::Unchanged);
        assert_eq!(
            driver.advance(start + FIRST_RESPONSE * 2, 886, 377, false),
            Action::Wheel(IntPoint::new(380, 303), Method::System, -120)
        );
        assert!(!driver.successful);
    }

    #[test]
    fn parking_pumps_messages_and_does_not_count_hover_as_wheel_progress() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), system(-120));
        driver.parked(start);
        driver.observe(at(start, 12), progress(100));
        assert_eq!(driver.advance(at(start, 20), 500, 400, false), Action::Wait);
        let sent = start + PARK_DELAY;
        assert_eq!(driver.advance(sent, 500, 400, false), system(-120));
        driver.observe(sent + SAMPLE_INTERVAL, Sample::Unchanged);
        assert_eq!(
            driver.advance(sent + FIRST_RESPONSE, 500, 400, false),
            Action::Wait
        );
        driver.observe(sent + FIRST_RESPONSE, Sample::Unchanged);
        assert_eq!(
            driver.advance(sent + FIRST_RESPONSE, 500, 400, false),
            Action::Unavailable
        );
    }

    #[test]
    fn chromium_burst_needs_quiet_frames_even_after_a_repaint_hiccup() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), system(-120));
        let mut height = 400;
        for ms in [24, 68, 114, 174, 224, 270, 326] {
            driver.observe(at(start, ms), progress(20));
            height += 20;
            driver.observe(at(start, ms + 40), Sample::Unchanged);
            assert_eq!(
                driver.advance(at(start, ms + 40), height, 400, false),
                Action::Wait
            );
        }
        driver.observe(at(start, 385), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 385), height, 400, false),
            Action::Wait
        );
        assert_eq!(
            driver.advance(at(start, 400), height, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 401), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 401), height, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 431), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 431), height, 400, false),
            system(-120)
        );
    }

    #[test]
    fn perpetual_motion_has_a_hard_deadline_and_tiny_steps_never_ramp_above_one_notch() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        let mut height = 400;
        for i in 0..5 {
            let sent = start + MAX_SETTLE * i;
            assert_eq!(driver.advance(sent, height, 400, false), system(-120));
            for ms in (29..480).step_by(30) {
                driver.observe(at(sent, ms), progress(1));
                height += 1;
                assert_eq!(
                    driver.advance(at(sent, ms), height, 400, false),
                    Action::Wait
                );
            }
        }
    }

    #[test]
    fn large_measured_advance_scales_the_next_notch_to_half_a_pane() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), system(-120));
        for ms in [60, 120, 180] {
            driver.observe(at(start, ms), progress(120));
        }
        driver.observe(at(start, 285), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 285), 760, 400, false), system(-66));
    }

    #[test]
    fn third_gentle_reversal_reconnects_then_settles_before_resuming() {
        let mut driver = WheelCycle::with_initial_method(vec![POINT], Method::System);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), system(-120));
        for (i, delta) in [60, 30, 30].into_iter().enumerate() {
            let sent = at(start, i as u64 * 360);
            for ms in [60, 120, 195, 255, 300] {
                driver.observe(at(sent, ms), Sample::Frame(ScrollMatchOutcome::NoOverlap));
                assert_eq!(driver.advance(at(sent, ms), 400, 400, true), Action::Wait);
            }
            driver.observe(at(sent, 359), Sample::Unchanged);
            assert_eq!(driver.advance(at(sent, 359), 400, 400, true), Action::Wait);
            driver.observe(at(sent, 360), Sample::Unchanged);
            assert_eq!(driver.advance(at(sent, 360), 400, 400, true), system(delta));
        }
        driver.observe(at(start, 1200), progress(210));
        driver.observe(at(start, 1260), Sample::Reverse);
        driver.observe(at(start, 1319), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 1319), 610, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 1320), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 1320), 610, 400, false),
            system(-30)
        );
    }

    #[test]
    fn delayed_first_system_response_stays_on_the_original_target() {
        let other = IntPoint::new(20, 120);
        let mut driver = WheelCycle::new(vec![POINT, other]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(start + SAMPLE_INTERVAL, Sample::Unchanged);
        let sent = start + FIRST_RESPONSE;
        driver.observe(sent, Sample::Unchanged);
        let system = Action::Wheel(POINT, Method::System, -120);
        assert_eq!(driver.advance(sent, 400, 400, false), system);
        driver.observe(at(sent, 16), Sample::Unchanged);
        assert_eq!(driver.advance(at(sent, 128), 400, 400, false), Action::Wait);
        driver.observe(at(sent, 160), progress(80));
        assert_eq!(driver.advance(at(sent, 175), 480, 400, false), Action::Wait);
        assert_eq!(driver.advance(at(sent, 220), 480, 400, false), Action::Wait);
        driver.observe(at(sent, 265), Sample::Unchanged);
        assert_eq!(driver.advance(at(sent, 265), 480, 400, false), system);
    }

    #[test]
    fn ignored_post_and_dead_sidebar_reach_system_scroll_then_keep_the_working_point() {
        let sidebar = IntPoint::new(20, 120);
        let mut driver = WheelCycle::new(vec![sidebar, POINT]);
        let start = Instant::now();
        for (ms, point, method) in [
            (0, sidebar, Method::Posted),
            (320, sidebar, Method::System),
            (640, POINT, Method::Posted),
            (752, POINT, Method::System),
        ] {
            if ms > 0 {
                driver.observe(at(start, ms - 1), Sample::Unchanged);
                assert_eq!(
                    driver.advance(at(start, ms - 1), 400, 400, false),
                    Action::Wait
                );
                driver.observe(at(start, ms), Sample::Unchanged);
            }
            assert_eq!(
                driver.advance(at(start, ms), 400, 400, false),
                Action::Wheel(point, method, -120)
            );
            driver.observe(at(start, ms + 16), Sample::Unchanged);
        }
        driver.observe(at(start, 788), progress(40));
        driver.observe(at(start, 832), progress(40));
        assert_eq!(
            driver.advance(at(start, 858), 480, 400, false),
            Action::Wait
        );
        assert_eq!(
            driver.advance(at(start, 888), 480, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 937), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 937), 480, 400, false),
            Action::Wheel(POINT, Method::System, -120)
        );
    }

    #[test]
    fn after_manual_takeover_all_retries_stay_in_the_confirmed_pane() {
        let region = IntRect::new(0, 0, 800, 600);
        let pointer = IntPoint::new(120, 240);
        let pane = IntRect::new(400, 100, 300, 400);
        let initial = targets(target_area(region, None), Some(pointer), &[]);
        assert_eq!(initial[0], pointer);
        let area = target_area(region, Some(pane));
        assert!(!area.contains(initial[0]));
        let points = targets(area, Some(pointer), &[]);
        assert_eq!(points[0], IntPoint::new(550, 300));
        assert!(points.len() > 1);
        let count = points.len();
        let mut driver = WheelCycle::new(points);
        let start = Instant::now();
        for retry in 0..count * 2 {
            let now = start + FIRST_RESPONSE * retry as u32;
            driver.observe(now, Sample::Unchanged);
            let Action::Wheel(point, method, -120) = driver.advance(now, 700, 400, false) else {
                panic!("missing retry {retry}");
            };
            assert!(pane.contains(point));
            assert_eq!(method == Method::Posted, retry.is_multiple_of(2));
            driver.observe(now + SAMPLE_INTERVAL, Sample::Unchanged);
        }
        let end = start + FIRST_RESPONSE * (count * 2) as u32;
        driver.observe(end, Sample::Unchanged);
        assert_eq!(driver.advance(end, 700, 400, false), Action::Unavailable);
    }

    #[test]
    fn negative_screen_origin_clips_the_pane_and_never_falls_back_to_other_controls() {
        let region = IntRect::new(-910, -300, 800, 600);
        let pane = IntRect::new(720, -40, 180, 460);
        let area = target_area(region, Some(pane));
        assert_eq!(area, IntRect::new(-190, -300, 80, 420));
        let center = IntPoint::new(-150, -90);
        let blocked = IntRect::new(center.x, center.y, 8, 8);
        let points = targets(area, Some(IntPoint::new(-110, -100)), &[blocked]);
        assert!(!points.is_empty());
        assert!(
            points
                .iter()
                .all(|&p| area.contains(p) && !blocked.contains(p))
        );
        assert!(targets(area, Some(center), &[area]).is_empty());
        let absent = target_area(region, Some(IntRect::new(800, 100, 300, 100)));
        assert!(targets(absent, Some(center), &[]).is_empty());
    }

    #[test]
    fn animation_waits_for_quiet_then_fast_targets_keep_the_new_cadence() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        for ms in [20, 49, 85, 148] {
            driver.observe(at(start, ms), progress(28));
            assert_eq!(
                driver.advance(at(start, ms + 8), 512, 400, false),
                Action::Wait
            );
        }
        driver.observe(at(start, 205), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 210), 512, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 211), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 211), 512, 400, false),
            Action::Wait
        );
        let sent = at(start, 253);
        driver.observe(sent, Sample::Unchanged);
        assert_eq!(driver.advance(sent, 512, 400, false), wheel(-120));
        driver.observe(at(sent, 21), progress(100));
        driver.observe(at(sent, 148), Sample::Unchanged);
        assert_eq!(driver.advance(at(sent, 149), 612, 400, false), Action::Wait);
        assert_eq!(driver.advance(at(sent, 150), 612, 400, false), wheel(-120));
        driver.observe(at(sent, 188), Sample::Reverse);
        assert_eq!(
            driver.advance(at(sent, 191), 612, 400, false),
            Action::Manual
        );
    }

    #[test]
    fn a_700ms_response_resets_the_bottom_probes_and_a_stale_tick_cannot_confirm_bottom() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(at(start, 20), progress(80));
        driver.observe(at(start, 150), Sample::Unchanged);
        let sent = at(start, 150);
        assert_eq!(driver.advance(sent, 480, 400, false), wheel(-120));
        for ms in [149, 150, 299, 300, 450, 600, 699] {
            driver.observe(at(sent, ms), Sample::Unchanged);
            let expected = if matches!(ms, 150 | 300 | 450) {
                wheel(-120)
            } else {
                Action::Wait
            };
            assert_eq!(driver.advance(at(sent, ms), 480, 400, false), expected);
        }
        driver.observe(at(sent, 700), progress(80));
        driver.observe(at(sent, 805), Sample::Unchanged);
        let resumed = at(sent, 805);
        assert_eq!(driver.advance(resumed, 560, 400, false), wheel(-120));
        for ms in [150, 300, 450] {
            driver.observe(at(resumed, ms), Sample::Unchanged);
            assert_eq!(
                driver.advance(at(resumed, ms), 560, 400, false),
                wheel(-120)
            );
        }
        driver.observe(at(resumed, 999), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(resumed, 1800), 560, 400, false),
            Action::Wait
        );
        driver.observe(at(resumed, 1000), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(resumed, 1800), 560, 400, false),
            Action::Bottom
        );
    }

    #[test]
    fn confirmed_idle_counts_toward_a_full_second_but_a_900ms_response_still_wins() {
        for responds in [true, false] {
            let mut driver = WheelCycle::new(vec![POINT]);
            let start = Instant::now();
            assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
            driver.observe(at(start, 20), progress(80));
            driver.observe(at(start, 40), Sample::Unchanged);
            let sent = at(start, 150);
            driver.observe(sent, Sample::Unchanged);
            assert_eq!(driver.advance(sent, 480, 400, false), wheel(-120));
            driver.observe(at(sent, 899), Sample::Unchanged);
            assert_eq!(driver.advance(at(sent, 899), 480, 400, false), Action::Wait);
            if responds {
                driver.observe(at(sent, 900), progress(80));
                driver.observe(at(sent, 1005), Sample::Unchanged);
                assert_eq!(driver.advance(at(sent, 1005), 560, 400, false), wheel(-120));
            } else {
                driver.observe(at(sent, 919), Sample::Unchanged);
                assert_eq!(
                    driver.advance(at(sent, 1000), 480, 400, false),
                    Action::Wait
                );
                driver.observe(at(sent, 920), Sample::Unchanged);
                assert_eq!(
                    driver.advance(at(sent, 1000), 480, 400, false),
                    Action::Bottom
                );
            }
        }
    }

    #[test]
    fn delayed_samples_cannot_push_another_probe_into_the_passive_half() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(at(start, 20), progress(80));
        let sent = at(start, 150);
        driver.observe(sent, Sample::Unchanged);
        assert_eq!(driver.advance(sent, 480, 400, false), wheel(-120));
        for ms in [225, 456] {
            driver.observe(at(sent, ms), Sample::Unchanged);
            assert_eq!(driver.advance(at(sent, ms), 480, 400, false), wheel(-120));
        }
        for ms in [690, 900, 999] {
            driver.observe(at(sent, ms), Sample::Unchanged);
            assert_eq!(driver.advance(at(sent, ms), 480, 400, false), Action::Wait);
        }
        driver.observe(at(sent, 1000), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(sent, 1000), 480, 400, false),
            Action::Bottom
        );
    }

    #[test]
    fn an_eighty_ms_pause_mid_animation_does_not_issue_another_wheel() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(at(start, 30), progress(30));
        driver.observe(at(start, 80), progress(30));
        driver.observe(at(start, 160), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 160), 460, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 170), progress(20));
        driver.observe(at(start, 274), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 274), 480, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 275), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 275), 480, 400, false), wheel(-120));
    }

    #[test]
    fn a_90ms_present_captured_at_110ms_cannot_confirm_a_100ms_wheel() {
        let start = Instant::now();
        let mut driver = WheelCycle::new(vec![POINT]);
        let sent = at(start, 100);
        assert_eq!(driver.advance(sent, 400, 400, false), wheel(-120));
        let observation = super::super::Observation {
            present_at: at(start, 90),
            captured_at: at(start, 110),
            sample: progress(80),
            height: 480,
            position: 80,
            viewport: None,
            revision: 1,
            final_frame: false,
        };
        assert!(observation.captured_at > sent);
        driver.observe_frame(observation);
        driver.observe(at(start, 250), Sample::Unchanged);
        assert_eq!(
            driver.advance(at(start, 250), 480, 400, false),
            Action::Wait
        );
        assert_eq!(
            driver.advance(sent + FIRST_RESPONSE, 480, 400, false),
            Action::Wait
        );
        driver.observe(sent + FIRST_RESPONSE, Sample::Unchanged);
        assert_eq!(
            driver.advance(sent + FIRST_RESPONSE, 480, 400, false),
            system(-120)
        );
        assert!(!driver.successful);
    }

    #[test]
    fn late_page_load_and_stale_samples_cannot_trigger_a_second_impulse() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(start - SAMPLE_INTERVAL, progress(40));
        for ms in (16..=288).step_by(16) {
            driver.observe(at(start, ms), Sample::Unchanged);
            assert_eq!(driver.advance(at(start, ms), 400, 400, false), Action::Wait);
        }
        assert_eq!(
            driver.advance(at(start, 300), 400, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 304), progress(72));
        assert_eq!(
            driver.advance(at(start, 311), 472, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 324), progress(28));
        assert_eq!(
            driver.advance(at(start, 378), 500, 400, false),
            Action::Wait
        );
        driver.observe(at(start, 429), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 429), 500, 400, false), wheel(-120));
    }

    #[test]
    fn missing_segment_backtracks_on_original_target_and_resumes_with_smaller_steps() {
        let mut driver = WheelCycle::new(vec![POINT]);
        let start = Instant::now();
        let gap = Sample::Frame(ScrollMatchOutcome::NoOverlap);
        assert_eq!(driver.advance(start, 400, 400, true), Action::Gap);
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(at(start, 50), gap);
        assert_eq!(driver.advance(at(start, 145), 400, 400, true), Action::Wait);
        driver.observe(at(start, 210), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 210), 400, 400, true), wheel(60));
        driver.observe(at(start, 231), progress(170));
        driver.observe(at(start, 370), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 370), 570, 400, false), wheel(-60));
        driver.observe(at(start, 395), progress(140));
        driver.observe(at(start, 548), Sample::Unchanged);
        assert_eq!(driver.advance(at(start, 548), 710, 400, false), wheel(-60));
    }

    #[test]
    fn three_failed_recovery_attempts_leave_control_with_the_user() {
        let mut driver = WheelCycle::new(vec![POINT, IntPoint::new(220, 120)]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        for (i, expected) in [wheel(60), wheel(30), wheel(30), Action::Gap]
            .into_iter()
            .enumerate()
        {
            let ms = i as u64 * 300;
            driver.observe(
                at(start, ms + 32),
                Sample::Frame(ScrollMatchOutcome::NoOverlap),
            );
            driver.observe(at(start, ms + 300), Sample::Unchanged);
            assert_eq!(
                driver.advance(at(start, ms + 300), 400, 400, true),
                expected
            );
        }
    }
}
