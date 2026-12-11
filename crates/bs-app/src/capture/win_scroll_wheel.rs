use super::{SAMPLE_INTERVAL, Sample, ScrollMatchOutcome, WHEEL_INTERVAL};
use bs_core::{IntPoint, IntRect};
use std::time::Instant;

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
}

pub(super) fn targets(
    region: IntRect,
    pointer: Option<IntPoint>,
    viewport: Option<IntRect>,
    blocked: &[IntRect],
) -> Vec<IntPoint> {
    let center = viewport
        .map(|r| IntPoint::new(region.x + r.x + r.width / 2, region.y + r.y + r.height / 2));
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
    for p in pointer.into_iter().chain(center).chain(grid) {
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
}

struct Dispatch {
    at: Instant,
    height: u32,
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
        }
    }

    pub(super) fn observe(&mut self, at: Instant, sample: Sample) {
        if let Some(sent) = &mut self.pending
            && at >= sent.at
        {
            sent.observation.sampled = true;
            sent.observation.matched |= matches!(
                sample,
                Sample::AlreadyCaptured | Sample::Frame(ScrollMatchOutcome::Matched { .. })
            );
        }
    }

    pub(super) fn advance(
        &mut self,
        now: Instant,
        height: u32,
        viewport: u32,
        gap: bool,
    ) -> Action {
        if let Some(sent) = &self.pending {
            if now < sent.at + WHEEL_INTERVAL || !sent.observation.sampled {
                return Action::Wait;
            }
            if gap {
                return Action::Gap;
            }
            let advance = height.saturating_sub(sent.height);
            if sent.observation.matched {
                self.successful = true;
                self.quiet = 0;
                self.delta = bs_capture::adjusted_wheel_delta(self.delta, advance, viewport, false);
            } else if self.successful {
                self.quiet += 1;
                if self.quiet >= 4 {
                    return Action::Bottom;
                }
            } else {
                self.next_method();
            }
        }
        let Some(&point) = self.targets.get(self.target) else {
            return Action::Unavailable;
        };
        self.pending = Some(Dispatch {
            at: now,
            height,
            observation: Observation::default(),
        });
        Action::Wheel(point, self.method, -self.delta)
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
