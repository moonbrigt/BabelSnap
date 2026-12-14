use super::{SAMPLE_INTERVAL, Sample, ScrollMatchOutcome, WHEEL_INTERVAL};
use bs_core::{IntPoint, IntRect};
use std::time::{Duration, Instant};

// A late initial render must not get a second impulse just because several
// unchanged frames have been sampled since the first dispatch.
pub(super) const FIRST_RESPONSE: Duration = Duration::from_millis(320);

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
    sampled: bool,
    matched: bool,
    reversed: bool,
    last_motion: Option<Instant>,
}

struct Dispatch {
    at: Instant,
    height: u32,
    recovery: bool,
    observation: Observation,
}

pub(super) struct WheelCycle {
    targets: Vec<IntPoint>,
    target: usize,
    method: Method,
    pending: Option<Dispatch>,
    delta: i32,
    successful: bool,
    quiet: u8,
    corrections: u8,
    furthest: u32,
}

impl WheelCycle {
    pub(super) fn new(targets: Vec<IntPoint>) -> Self {
        Self {
            targets,
            target: 0,
            method: Method::Posted,
            pending: None,
            delta: 120,
            successful: false,
            quiet: 0,
            corrections: 0,
            furthest: 0,
        }
    }

    pub(super) fn observe(&mut self, at: Instant, sample: Sample) {
        if let Some(sent) = &mut self.pending
            && at >= sent.at
        {
            sent.observation.sampled = true;
            let motion = matches!(
                sample,
                Sample::Reverse
                    | Sample::AlreadyCaptured
                    | Sample::Frame(ScrollMatchOutcome::Matched { .. })
            );
            sent.observation.matched |= motion;
            sent.observation.reversed |= matches!(sample, Sample::Reverse);
            if motion || matches!(sample, Sample::Frame(ScrollMatchOutcome::NoOverlap)) {
                sent.observation.last_motion = Some(at);
            }
        }
    }

    pub(super) fn advance(
        &mut self,
        now: Instant,
        height: u32,
        viewport: u32,
        gap: bool,
    ) -> Action {
        let mut recover = false;
        if let Some(sent) = &self.pending {
            if !sent.observation.sampled {
                return Action::Wait;
            }
            if sent.observation.reversed && !sent.recovery {
                return if gap { Action::Gap } else { Action::Manual };
            }
            let advance = height.saturating_sub(sent.height);
            // Keep a generous first-response timeout. Once a movement has been
            // verified, wait for the last animation frame and pace by movement.
            let delay = if gap {
                Duration::from_millis(190)
            } else if sent.observation.matched {
                let fraction = u64::from(advance.min(viewport)) * 120 / u64::from(viewport.max(1));
                Duration::from_millis(72 + fraction)
            } else if self.successful {
                WHEEL_INTERVAL
            } else if self.target == 0 {
                // Both delivery methods can start a delayed render. Do not
                // attribute it to another pane before this window expires.
                FIRST_RESPONSE
            } else {
                Duration::from_millis(112)
            };
            if now < sent.at + delay
                || (now < sent.at + Duration::from_millis(600)
                    && sent
                        .observation
                        .last_motion
                        .is_some_and(|at| now < at + Duration::from_millis(48)))
            {
                return Action::Wait;
            }
            if gap {
                if self.corrections >= 2 {
                    return Action::Gap;
                }
                self.corrections += 1;
                self.furthest = self.furthest.max(height);
                self.delta = (self.delta / 2).max(30);
                recover = true;
            } else if sent.observation.matched || sent.recovery {
                self.successful = true;
                self.quiet = 0;
                if !sent.recovery && height > self.furthest {
                    self.corrections = 0;
                    self.furthest = height;
                }
                if !sent.recovery {
                    self.delta =
                        bs_capture::adjusted_wheel_delta(self.delta, advance, viewport, false);
                }
            } else if self.successful {
                self.quiet += 1;
                if self.quiet >= 4 {
                    return Action::Bottom;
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
            at: now,
            height,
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
        self.quiet = 0;
        self.delta = 120;
        match self.method {
            Method::Posted => self.method = Method::System,
            Method::System => {
                self.target += 1;
                self.method = Method::Posted;
            }
        }
    }

    pub(super) fn pointer_moved(&self, now: Instant, start: IntPoint, point: IntPoint) -> bool {
        let synthetic = self.method == Method::System
            && self.targets.get(self.target) == Some(&point)
            && self
                .pending
                .as_ref()
                .is_some_and(|sent| now < sent.at + SAMPLE_INTERVAL);
        !synthetic && (point.x.abs_diff(start.x) > 8 || point.y.abs_diff(start.y) > 8)
    }
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn delayed_first_system_response_stays_on_the_original_target() {
        let other = IntPoint::new(20, 120);
        let mut driver = WheelCycle::new(vec![POINT, other]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        driver.observe(start + SAMPLE_INTERVAL, Sample::Unchanged);
        let sent = start + FIRST_RESPONSE;
        let system = Action::Wheel(POINT, Method::System, -120);
        assert_eq!(driver.advance(sent, 400, 400, false), system);
        driver.observe(at(sent, 16), Sample::Unchanged);
        assert_eq!(driver.advance(at(sent, 128), 400, 400, false), Action::Wait);
        driver.observe(at(sent, 160), progress(80));
        assert_eq!(driver.advance(at(sent, 175), 480, 400, false), Action::Wait);
        assert_eq!(driver.advance(at(sent, 220), 480, 400, false), system);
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
                assert_eq!(
                    driver.advance(at(start, ms - 1), 400, 400, false),
                    Action::Wait
                );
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
            let Action::Wheel(point, method, -120) = driver.advance(now, 700, 400, false) else {
                panic!("missing retry {retry}");
            };
            assert!(pane.contains(point));
            assert_eq!(method == Method::Posted, retry.is_multiple_of(2));
            driver.observe(now + SAMPLE_INTERVAL, Sample::Unchanged);
        }
        let end = start + FIRST_RESPONSE * (count * 2) as u32;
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
    fn animation_settles_before_next_tick_but_a_fast_target_beats_the_old_interval() {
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
        assert_eq!(driver.advance(at(start, 210), 512, 400, false), wheel(-120));
        driver.observe(at(start, 231), progress(100));
        assert_eq!(driver.advance(at(start, 330), 612, 400, false), wheel(-120));
        driver.observe(at(start, 350), Sample::Reverse);
        assert_eq!(
            driver.advance(at(start, 353), 612, 400, false),
            Action::Manual
        );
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
        assert_eq!(driver.advance(at(start, 378), 500, 400, false), wheel(-120));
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
        assert_eq!(driver.advance(at(start, 210), 400, 400, true), wheel(60));
        driver.observe(at(start, 231), progress(170));
        assert_eq!(driver.advance(at(start, 370), 570, 400, false), wheel(-60));
        driver.observe(at(start, 395), progress(140));
        assert_eq!(driver.advance(at(start, 548), 710, 400, false), wheel(-60));
    }

    #[test]
    fn two_failed_recovery_attempts_leave_control_with_the_user() {
        let mut driver = WheelCycle::new(vec![POINT, IntPoint::new(220, 120)]);
        let start = Instant::now();
        assert_eq!(driver.advance(start, 400, 400, false), wheel(-120));
        for (i, expected) in [wheel(60), wheel(30), Action::Gap].into_iter().enumerate() {
            let ms = i as u64 * 300;
            driver.observe(
                at(start, ms + 32),
                Sample::Frame(ScrollMatchOutcome::NoOverlap),
            );
            assert_eq!(
                driver.advance(at(start, ms + 300), 400, 400, true),
                expected
            );
        }
    }
}
