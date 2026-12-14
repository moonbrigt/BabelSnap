use std::time::Instant;

use bs_platform::diagnostics::{self, Event, Trace};

// One-millisecond buckets keep memory and paint-time work bounded for long sessions.
const OVERFLOW: usize = 2_001;

pub(super) struct FrameStats {
    trace: Trace,
    count: u64,
    sum_us: u128,
    max_us: u64,
    histogram: [u64; OVERFLOW + 1],
}

impl FrameStats {
    pub(super) fn start(trace: Trace) -> Option<Box<Self>> {
        diagnostics::enabled().then(|| Box::new(Self::new(trace)))
    }

    fn new(trace: Trace) -> Self {
        Self {
            trace,
            count: 0,
            sum_us: 0,
            max_us: 0,
            histogram: [0; OVERFLOW + 1],
        }
    }

    pub(super) fn measure<T>(&mut self, paint: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let result = paint();
        self.observe(started.elapsed().as_micros() as u64);
        result
    }

    fn observe(&mut self, us: u64) {
        self.count += 1;
        self.sum_us += u128::from(us);
        self.max_us = self.max_us.max(us);
        let bucket = us.div_ceil(1000).min(OVERFLOW as u64) as usize;
        self.histogram[bucket] += 1;
    }

    fn percentile_us(&self, percentile: u64) -> Result<u64, u64> {
        let rank = (u128::from(self.count) * u128::from(percentile)).div_ceil(100) as u64;
        let mut seen = 0;
        for (ms, count) in self.histogram[..OVERFLOW].iter().enumerate() {
            seen += count;
            if seen >= rank {
                return Ok((ms as u64 * 1000).min(self.max_us));
            }
        }
        Err((OVERFLOW as u64 - 1) * 1000)
    }
}

impl Drop for FrameStats {
    fn drop(&mut self) {
        if self.count > 0 {
            diagnostics::record(|| {
                Event::frames(
                    self.trace,
                    self.count,
                    (self.sum_us / u128::from(self.count)) as u64,
                    self.percentile_us(50),
                    self.percentile_us(95),
                    self.max_us,
                )
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p95_distinguishes_slow_frames_from_a_single_outlier() {
        let mut stats = FrameStats::new(Trace::default());
        for us in [16_000; 94]
            .into_iter()
            .chain([1_100_000; 5])
            .chain([10_000_000])
        {
            stats.observe(us);
        }
        assert_eq!(stats.percentile_us(50), Ok(16_000));
        assert_eq!(stats.percentile_us(95), Ok(1_100_000));
        assert_eq!(stats.max_us, 10_000_000);
    }

    #[test]
    fn p95_reports_a_lower_bound_for_overflow() {
        let mut stats = FrameStats::new(Trace::default());
        for us in [3_000_000; 5].into_iter().chain([10_000_000]) {
            stats.observe(us);
        }
        assert_eq!(stats.percentile_us(50), Err(2_000_000));
        assert_eq!(stats.percentile_us(95), Err(2_000_000));
        assert_eq!(stats.max_us, 10_000_000);
    }
}
