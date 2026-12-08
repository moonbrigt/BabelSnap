use crate::{CaptureError, TallPngEncoder};
use bs_core::ScrollMatchOutcome;
use bs_platform::CapturedFrame;
use serde::Serialize;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// One private directory per run prevents concurrent sessions from overwriting frames.
pub struct ScrollDebugDump {
    directory: PathBuf,
    entries: Vec<Entry>,
}
#[derive(Serialize)]
struct Entry {
    frame_count: u32,
    stitched_height: u32,
    stationary_streak: u32,
    outcome: &'static str,
    shift_px: Option<u32>,
    seam_in_prev: Option<u32>,
    seam_in_next: Option<u32>,
    score: Option<f32>,
}
impl ScrollDebugDump {
    pub fn open(root: Option<&Path>) -> Result<Option<Self>, CaptureError> {
        let root = match root {
            Some(path) => path,
            None if std::env::var_os("BABELSNAP_SCROLL_DEBUG").as_deref()
                == Some(std::ffi::OsStr::new("1")) =>
            {
                Path::new(".tmp/scroll-debug")
            }
            None => return Ok(None),
        };
        fs::create_dir_all(root)?;
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        loop {
            let dir = root.join(format!(
                "scroll-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    return Ok(Some(Self {
                        directory: dir,
                        entries: Vec::new(),
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub(crate) fn record(
        &mut self,
        frame: &CapturedFrame,
        height: u32,
        streak: u32,
        result: Option<ScrollMatchOutcome>,
        limited: bool,
    ) -> Result<(), CaptureError> {
        let index = self.entries.len() as u32 + 1;
        let file = File::create(self.directory.join(format!("frame-{index:04}.png")))?;
        TallPngEncoder::encode(file, frame.width, frame.height, |w| {
            w.write_band(&frame.rgba)
        })?;
        let mut entry = Entry {
            frame_count: index,
            stitched_height: height,
            stationary_streak: streak,
            outcome: "initial",
            shift_px: None,
            seam_in_prev: None,
            seam_in_next: None,
            score: None,
        };
        match result {
            Some(ScrollMatchOutcome::Matched {
                shift_px,
                seam_in_prev,
                seam_in_next,
                score,
            }) => {
                entry.outcome = "matched";
                entry.shift_px = Some(shift_px);
                entry.seam_in_prev = Some(seam_in_prev);
                entry.seam_in_next = Some(seam_in_next);
                entry.score = Some(score);
            }
            Some(ScrollMatchOutcome::Stationary) => entry.outcome = "stationary",
            Some(ScrollMatchOutcome::NoOverlap) => entry.outcome = "no_overlap",
            None if limited => entry.outcome = "height_limit",
            None => {}
        }
        self.entries.push(entry);
        Ok(())
    }
    pub fn finish(self) -> Result<PathBuf, CaptureError> {
        let file = File::create(self.directory.join("session.json"))?;
        serde_json::to_writer_pretty(file, &self.entries)?;
        Ok(self.directory)
    }
}
