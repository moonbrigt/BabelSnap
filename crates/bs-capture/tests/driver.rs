use bs_capture::*;
use bs_core::IntRect;
use bs_platform::{CapturedFrame, PlatformError, ScreenCapturer, ScrollInjector};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
struct Mock {
    captures: AtomicUsize,
    wheels: Mutex<Vec<i32>>,
    signal: Option<(ScrollControls, bool)>,
}
impl ScreenCapturer for Mock {
    fn capture_primary_size(&self) -> Result<(u32, u32), PlatformError> {
        unreachable!()
    }
    fn capture_region_rgba(&self, rect: IntRect) -> Result<CapturedFrame, PlatformError> {
        assert_eq!(rect, region());
        let index = self.captures.fetch_add(1, Ordering::SeqCst);
        let shift = 19 * index.min(2) as u32;
        let rgba = (0..96)
            .flat_map(|y| {
                (0..64).flat_map(move |x| {
                    let t = (y + shift) * 9749 + x * 821;
                    let c = (t.wrapping_mul(t ^ 0x1337) >> 11) as u8;
                    [c, c, c, 255]
                })
            })
            .collect();
        Ok(CapturedFrame {
            width: 64,
            height: 96,
            rgba,
        })
    }
}
impl ScrollInjector for Mock {
    fn inject_wheel_delta(&self, delta: i32) -> Result<(), PlatformError> {
        self.wheels.lock().unwrap().push(delta);
        if let Some((controls, cancel)) = &self.signal {
            if *cancel {
                controls.cancellation.cancel()
            } else {
                controls.space_pressed()
            }
        }
        Ok(())
    }
}
fn region() -> IntRect {
    IntRect::new(-80, 12, 64, 96)
}
fn mock(signal: Option<(ScrollControls, bool)>) -> Arc<Mock> {
    Arc::new(Mock {
        captures: AtomicUsize::new(0),
        wheels: Mutex::new(Vec::new()),
        signal,
    })
}
#[tokio::test]
async fn automatic_scrolling_dumps_frames_and_stops_on_the_third_stationary_frame() {
    let temp = tempfile::tempdir().unwrap();
    let mock = mock(None);
    let mut events = Vec::new();
    let driver = AutoScrollDriver::new(
        mock.clone(),
        mock.clone(),
        region(),
        AutoScrollConfig {
            debug_dir: Some(temp.path().into()),
            settle_delay: Duration::ZERO,
            ..Default::default()
        },
    );
    let result = driver
        .run(&ScrollControls::default(), |e| events.push(e))
        .await
        .unwrap();
    assert_eq!(result.progress.status, ScrollStatus::BottomReached);
    assert_eq!(result.progress.frame_count, 6);
    assert_eq!(result.progress.stitched_height, 134);
    assert_eq!(result.progress.stationary_streak, 3);
    assert_eq!(*mock.wheels.lock().unwrap(), [-120; 5]);
    assert_eq!(
        events.iter().map(|e| e.stitched_height).collect::<Vec<_>>(),
        [96, 115, 134, 134, 134, 134]
    );
    let dir = result.debug_directory.unwrap();
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0]["outcome"], "initial");
    assert_eq!(entries[1]["shift_px"], 19);
    assert!(entries[1]["score"].as_f64().unwrap() > 0.95);
    assert_eq!(
        entries[1]["seam_in_prev"].as_u64().unwrap() - entries[1]["seam_in_next"].as_u64().unwrap(),
        19
    );
    assert_eq!(entries[5]["outcome"], "stationary");
    for i in 1..=6 {
        assert!(dir.join(format!("frame-{i:04}.png")).is_file());
    }
}
#[tokio::test]
async fn space_or_cancel_interrupts_settle_and_mouse_leave_prevents_next_wheel() {
    use bs_platform::diagnostics;
    let root = tempfile::tempdir().unwrap();
    let _session = diagnostics::start(root.path()).unwrap();
    diagnostics::set_developer(root.path(), true).unwrap();
    for cancel in [false, true] {
        let controls = ScrollControls::default();
        let mock = mock(Some((controls.clone(), cancel)));
        let driver = AutoScrollDriver::new(
            mock.clone(),
            mock.clone(),
            region(),
            AutoScrollConfig {
                settle_delay: Duration::from_secs(60),
                ..Default::default()
            },
        );
        let result = tokio::time::timeout(Duration::from_secs(2), driver.run(&controls, |_| {}))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            result.progress.status,
            if cancel {
                ScrollStatus::Cancelled
            } else {
                ScrollStatus::ManualTakeover
            }
        );
        assert_eq!(mock.captures.load(Ordering::SeqCst), 1);
        assert_eq!(mock.wheels.lock().unwrap().len(), 1);
        assert_eq!(result.session.unwrap().total_height(), 96);
    }
    let log = diagnostics::archive().unwrap().logs;
    let cancelled = log
        .lines()
        .find(|line| line.contains("stage=CaptureScroll ") && line.contains("outcome=cancelled"))
        .expect("cancelled scroll result");
    let id = cancelled
        .split_ascii_whitespace()
        .find(|field| field.starts_with("id="))
        .unwrap();
    assert!(!log.lines().any(|line| line.contains("outcome=ok")
        && line.split_ascii_whitespace().any(|field| field == id)));
    let controls = ScrollControls::default();
    let mock = mock(None);
    let driver = AutoScrollDriver::new(mock.clone(), mock.clone(), region(), Default::default());
    let result = driver
        .run(&controls, |_| {
            controls.pointer_moved(bs_core::IntPoint::new(0, 0), region())
        })
        .await
        .unwrap();
    assert_eq!(result.progress.status, ScrollStatus::ManualTakeover);
    assert!(mock.wheels.lock().unwrap().is_empty());
}
#[tokio::test]
async fn frame_and_pixel_limits_preserve_accepted_rows() {
    for (frames, height, want, count) in [
        (1, 120000, ScrollStatus::FrameLimit, 1),
        (10, 110, ScrollStatus::HeightLimit, 2),
    ] {
        let mock = mock(None);
        let result = AutoScrollDriver::new(
            mock.clone(),
            mock,
            region(),
            AutoScrollConfig {
                max_frames: frames,
                max_height: height,
                settle_delay: Duration::ZERO,
                ..Default::default()
            },
        )
        .run(&ScrollControls::default(), |_| {})
        .await
        .unwrap();
        assert_eq!(result.progress.status, want);
        assert_eq!(result.progress.frame_count, count);
        assert_eq!(result.session.unwrap().total_height(), 96);
    }
}
