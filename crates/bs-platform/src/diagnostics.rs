//! Process-wide, opt-in diagnostics. Producers enqueue metadata without waiting for disk I/O.
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use bs_core::{ModelAsset, ModelPoolCatalog, ModuleId, ProviderRegistry};

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_LINES: usize = 200;
static ENABLED: AtomicBool = AtomicBool::new(false);
static SINK: OnceLock<Sink> = OnceLock::new();

struct Sink {
    path: PathBuf,
    forced: bool,
    selection_stderr: bool,
    disk_write_failed: AtomicBool,
    worker: Mutex<Option<Worker>>,
    lines: Mutex<VecDeque<String>>,
    output: Mutex<()>,
    generation: AtomicU64,
    revision: AtomicU64,
}

struct Worker {
    sender: SyncSender<Entry>,
    thread: JoinHandle<()>,
}

struct Entry {
    generation: u64,
    time: SystemTime,
    event: Event,
}

pub struct Session;

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(sink) = SINK.get() {
            let mut worker = sink.worker.lock().expect("diagnostics worker poisoned");
            stop(&mut worker);
            ENABLED.store(false, Relaxed);
        }
    }
}

pub fn start(data_root: &Path) -> io::Result<Session> {
    let enabled = |key| std::env::var_os(key).as_deref() == Some("1".as_ref());
    let selection_stderr = enabled("BABELSNAP_SELECTION_LOG");
    initialize(data_root, enabled("BABELSNAP_DIAG_LOG"), selection_stderr)
}

fn initialize(data_root: &Path, forced: bool, selection_stderr: bool) -> io::Result<Session> {
    SINK.set(Sink {
        path: log_path(data_root),
        forced: forced || selection_stderr,
        selection_stderr,
        disk_write_failed: AtomicBool::new(false),
        worker: Mutex::new(None),
        lines: Mutex::new(VecDeque::new()),
        output: Mutex::new(()),
        generation: AtomicU64::new(0),
        revision: AtomicU64::new(0),
    })
    .map_err(|_| io::Error::other("diagnostics already initialized"))?;
    set_developer(data_root, false)?;
    Ok(Session)
}

pub fn log_path(data_root: &Path) -> PathBuf {
    data_root.join("logs").join("diagnostics.log")
}

pub fn set_developer(data_root: &Path, developer: bool) -> io::Result<()> {
    let Some(sink) = SINK
        .get()
        .filter(|sink| sink.directory().parent() == Some(data_root))
    else {
        return Ok(());
    };
    let wanted = developer || sink.forced;
    let mut worker = sink.worker.lock().expect("diagnostics worker poisoned");
    if wanted && worker.is_none() {
        let (sender, receiver) = mpsc::sync_channel::<Entry>(256);
        let thread = thread::Builder::new()
            .name("babelsnap-diagnostics".into())
            .spawn(move || {
                while let Ok(entry) = receiver.recv() {
                    sink.write(entry);
                }
            })?;
        *worker = Some(Worker { sender, thread });
        ENABLED.store(true, Relaxed);
    } else if !wanted && worker.is_some() {
        ENABLED.store(false, Relaxed);
        stop(&mut worker);
    }
    Ok(())
}

fn stop(worker: &mut Option<Worker>) {
    if let Some(Worker { sender, thread }) = worker.take() {
        drop(sender);
        let _ = thread.join();
    }
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

pub fn path() -> Option<&'static Path> {
    SINK.get().map(|sink| sink.path.as_path())
}

pub fn revision() -> u64 {
    SINK.get().map_or(0, |sink| sink.revision.load(Relaxed))
}

pub fn disk_write_failed() -> bool {
    SINK.get()
        .is_some_and(|sink| sink.disk_write_failed.load(Relaxed))
}

pub fn recent() -> String {
    SINK.get().map_or_else(String::new, |sink| {
        sink.lines
            .lock()
            .expect("diagnostics lines poisoned")
            .iter()
            .map(String::as_str)
            .collect()
    })
}

pub fn clear() -> io::Result<()> {
    let Some(sink) = SINK.get() else {
        return Ok(());
    };
    let _output = sink.output.lock().expect("diagnostics output poisoned");
    match OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&sink.path)
    {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            sink.disk_write_failed.store(true, Relaxed);
            sink.revision.fetch_add(1, Relaxed);
            return Err(error);
        }
    }
    sink.disk_write_failed.store(false, Relaxed);
    sink.generation.fetch_add(1, Relaxed);
    sink.lines
        .lock()
        .expect("diagnostics lines poisoned")
        .clear();
    sink.revision.fetch_add(1, Relaxed);
    Ok(())
}

impl Sink {
    fn directory(&self) -> &Path {
        self.path.parent().expect("diagnostics parent")
    }

    fn write(&self, entry: Entry) {
        let _output = self.output.lock().expect("diagnostics output poisoned");
        if !enabled() || entry.generation != self.generation.load(Relaxed) {
            return;
        }
        let echo = self.selection_stderr && matches!(entry.event.0, EventData::Selection { .. });
        let line = entry.event.line(entry.time);
        if echo {
            let _ = io::stderr().write_all(line.as_bytes());
        }
        // A later successful write cannot restore events missed by the file.
        if append(self.directory(), &self.path, &line).is_err() {
            self.disk_write_failed.store(true, Relaxed);
        }
        let mut lines = self.lines.lock().expect("diagnostics lines poisoned");
        if lines.len() == MAX_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
        self.revision.fetch_add(1, Relaxed);
    }
}

fn append(directory: &Path, path: &Path, line: &str) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata()?.len();
    if size + line.len() as u64 > MAX_BYTES {
        // Open the replacement handle without append-only access, which cannot truncate on Windows.
        file = OpenOptions::new().write(true).truncate(true).open(path)?;
    }
    file.write_all(line.as_bytes())
}

#[inline]
pub fn record(event: impl FnOnce() -> Event) {
    if enabled() {
        enqueue(event());
    }
}

fn enqueue(event: Event) {
    if let Some(sink) = SINK.get()
        && let Ok(worker) = sink.worker.try_lock()
        && let Some(worker) = worker.as_ref()
    {
        let _ = worker.sender.try_send(Entry {
            generation: sink.generation.load(Relaxed),
            time: SystemTime::now(),
            event,
        });
    }
}

/// Use registry-owned values even for a custom endpoint or a user-assigned model name.
pub fn model_key(model: &ModelAsset) -> &'static str {
    static BUILT_INS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let known = BUILT_INS.get_or_init(|| {
        ModelPoolCatalog::default_assets()
            .into_iter()
            .map(|asset| (asset.id, asset.provider_key))
            .collect()
    });
    known
        .iter()
        .find(|(id, provider)| *id == model.id && *provider == model.provider_key)
        .map_or_else(
            || {
                ProviderRegistry::get(&model.provider_key)
                    .map_or("unknown", |descriptor| descriptor.key)
            },
            |(id, _)| id.as_str(),
        )
}

pub fn module_key(module: ModuleId) -> &'static str {
    match module {
        ModuleId::Capture => "capture",
        ModuleId::SilentOcr => "silent-ocr",
        ModuleId::IoTranslate => "io-translate",
        ModuleId::SelectionTranslate => "selection-translate",
        ModuleId::History => "history",
        ModuleId::Developer => "developer",
    }
}

#[derive(Clone, Copy)]
pub enum OperationKind {
    Ocr,
    Translate,
}

pub struct Operation {
    kind: OperationKind,
    module: Option<ModuleId>,
    engine: &'static str,
    count: usize,
    started: Instant,
    outcome: ErrorCode,
}

impl Operation {
    #[inline]
    pub fn start(kind: OperationKind, module: Option<ModuleId>, started: Instant) -> Option<Self> {
        enabled().then_some(Self {
            kind,
            module,
            engine: "unknown",
            count: 0,
            started,
            outcome: ErrorCode::Cancelled,
        })
    }

    pub fn model(&mut self, model: &ModelAsset) {
        self.engine = model_key(model);
    }

    pub fn native_ocr(&mut self) {
        self.engine = bs_core::catalog::WINDOWS_NATIVE_OCR;
    }

    pub fn count(&mut self, count: usize) {
        self.count = count;
    }

    pub fn finish(mut self, outcome: ErrorCode) {
        self.outcome = outcome;
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        record(|| {
            Event(EventData::Operation {
                kind: self.kind,
                module: self.module,
                engine: self.engine,
                count: self.count,
                elapsed: self.started.elapsed(),
                outcome: self.outcome,
            })
        });
    }
}

#[derive(Clone, Copy)]
pub enum ErrorCode {
    Ok,
    Empty,
    Validation,
    ConfirmationRequired,
    Unauthorized,
    RateLimited,
    PayloadTooLarge,
    Timeout,
    Network,
    Upstream,
    NotInstalled,
    Storage,
    Config,
    Failed,
    Started,
    Cancelled,
}

impl ErrorCode {
    fn key(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Empty => "empty",
            Self::Validation => "validation",
            Self::ConfirmationRequired => "confirmation_required",
            Self::Unauthorized => "unauthorized",
            Self::RateLimited => "rate_limited",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Upstream => "upstream",
            Self::NotInstalled => "not_installed",
            Self::Storage => "storage",
            Self::Config => "config",
            Self::Failed => "failed",
            Self::Started => "started",
            Self::Cancelled => "cancelled",
        }
    }
}

pub struct Event(EventData);

/// Milestones count from the initiating action; intervals are measured separately.
/// Only fixed labels and process-local sequence numbers cross this boundary.
#[derive(Clone, Copy, Debug)]
pub enum Stage {
    WindowShow,
    WindowReady,
    WindowRequest,
    WindowResponse,
    WindowDelivered,
    NetworkRequest,
    NetworkResponse,
    NetworkBody,
    ModelLoad,
    ModelJobUnavailable,
    HistoryWrite,
    SelectionQueue,
    SelectionKeysHeld,
    SelectionAcquired,
    SelectionFeedback,
    SelectionRequest,
    SelectionResponse,
    SelectionDelivered,
    CaptureDispatch,
    DesktopGrab,
    WindowCandidates,
    OverlayInputReady,
    OverlayFirstPointer,
    OverlayPointerPaint,
    OverlayFirstPaint,
    ImageQueue,
    ImageTranslated,
    ImageDelivered,
    OcrQueue,
    OcrModelQueue,
    OcrModelLoad,
    OcrInfer,
    OcrLayout,
    OcrRecognized,
    OcrEditable,
    OcrReused,
    OcrTranslateRequest,
    OcrTranslateResponse,
    OcrTranslateDelivered,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Trace(Option<(u64, Instant)>);

impl Trace {
    pub fn start() -> Self {
        if enabled() {
            Self::since(Instant::now())
        } else {
            Self::default()
        }
    }

    pub fn since(start: Instant) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(enabled().then(|| (NEXT.fetch_add(1, Relaxed), start)))
    }

    pub fn step(self, stage: Stage) {
        if let Some((id, start)) = self.0 {
            record(|| {
                Event(EventData::Timing {
                    id,
                    stage,
                    elapsed: start.elapsed(),
                    interval: false,
                })
            });
        }
    }

    pub fn duration(self, stage: Stage, elapsed: Duration) {
        if let Some((id, _)) = self.0 {
            record(|| {
                Event(EventData::Timing {
                    id,
                    stage,
                    elapsed,
                    interval: true,
                })
            });
        }
    }
}

#[derive(Clone, Copy)]
pub enum UpdateStage {
    Check,
    Download,
    Verify,
    Apply,
}

/// Only internal stage names and numeric DXGI errors may reach the log.
#[derive(Clone, Copy, Debug)]
pub struct ScrollFallback {
    pub(crate) stage: &'static str,
    pub(crate) code: Option<i32>,
    pub(crate) trigger: Option<i32>,
}

/// Scroll telemetry is limited to backend choice, dimensions, counts and timings.
pub enum ScrollEvent {
    Start {
        fallback: Option<ScrollFallback>,
        w: i32,
        h: i32,
    },
    NoOverlap {
        capture_us: u64,
        match_us: u64,
        queue: usize,
        compacted: u32,
    },
    Summary {
        dxgi: bool,
        frames: u64,
        matched: u64,
        stationary: u64,
        no_overlap: u64,
        compacted: u32,
        capture_us: [u64; 2],
        match_us: [u64; 2],
        height: u32,
    },
}

#[test]
fn scroll_start_reports_the_failed_operation_and_rebuild_trigger() {
    let event = ScrollEvent::Start {
        fallback: Some(ScrollFallback {
            stage: "duplicate_output",
            code: Some(0x80070005u32 as i32),
            trigger: Some(0x887A0026u32 as i32),
        }),
        w: 819,
        h: 595,
    };
    assert_eq!(
        event.line(42),
        "scroll stage=start backend=gdi w=819 h=595 fallback=duplicate_output hresult=0x80070005 trigger=0x887A0026 unix_ms=42\n"
    );
}

impl ScrollEvent {
    pub fn record(self) {
        record(|| Event(EventData::Scroll(self)));
    }

    fn line(self, unix_ms: u128) -> String {
        let backend = |dxgi| if dxgi { "dxgi" } else { "gdi" };
        match self {
            Self::Start { fallback, w, h } => {
                let mut line = format!(
                    "scroll stage=start backend={} w={w} h={h}",
                    backend(fallback.is_none())
                );
                if let Some(reason) = fallback {
                    line.push_str(&format!(" fallback={}", reason.stage));
                    if let Some(code) = reason.code {
                        line.push_str(&format!(" hresult=0x{code:08X}"));
                    }
                    if let Some(code) = reason.trigger {
                        line.push_str(&format!(" trigger=0x{code:08X}"));
                    }
                }
                format!("{line} unix_ms={unix_ms}\n")
            }
            Self::NoOverlap {
                capture_us,
                match_us,
                queue,
                compacted,
            } => format!(
                "scroll stage=no_overlap capture_us={capture_us} match_us={match_us} queue={queue} compacted={compacted} unix_ms={unix_ms}\n"
            ),
            Self::Summary {
                dxgi,
                frames,
                matched,
                stationary,
                no_overlap,
                compacted,
                capture_us: [c50, c95],
                match_us: [m50, m95],
                height,
            } => format!(
                "scroll stage=summary backend={} frames={frames} matched={matched} stationary={stationary} no_overlap={no_overlap} compacted={compacted} capture_p50_us={c50} capture_p95_us={c95} match_p50_us={m50} match_p95_us={m95} height={height} unix_ms={unix_ms}\n",
                backend(dxgi)
            ),
        }
    }
}

enum EventData {
    Scroll(ScrollEvent),
    Timing {
        id: u64,
        stage: Stage,
        elapsed: Duration,
        interval: bool,
    },
    Update {
        stage: UpdateStage,
        outcome: ErrorCode,
        elapsed: Duration,
        bytes: u64,
    },
    Selection {
        stage: &'static str,
        outcome: &'static str,
        elapsed: Duration,
    },
    Windows {
        count: usize,
        elapsed: Duration,
    },
    Frames {
        id: Option<u64>,
        count: u64,
        avg_us: u64,
        p50_us: Result<u64, u64>,
        p95_us: Result<u64, u64>,
        max_us: u64,
    },
    CaptureOcr {
        outcome: ErrorCode,
        elapsed: Duration,
    },
    Operation {
        kind: OperationKind,
        module: Option<ModuleId>,
        engine: &'static str,
        count: usize,
        elapsed: Duration,
        outcome: ErrorCode,
    },
}

impl Event {
    pub fn update(stage: UpdateStage, outcome: ErrorCode, elapsed: Duration, bytes: u64) -> Self {
        Self(EventData::Update {
            stage,
            outcome,
            elapsed,
            bytes,
        })
    }

    pub(crate) fn selection(stage: &'static str, outcome: &'static str, elapsed: Duration) -> Self {
        Self(EventData::Selection {
            stage,
            outcome,
            elapsed,
        })
    }

    pub fn windows(count: usize, elapsed: Duration) -> Self {
        Self(EventData::Windows { count, elapsed })
    }

    pub fn frames(
        trace: Trace,
        count: u64,
        avg_us: u64,
        p50_us: Result<u64, u64>,
        p95_us: Result<u64, u64>,
        max_us: u64,
    ) -> Self {
        Self(EventData::Frames {
            id: trace.0.map(|(id, _)| id),
            count,
            avg_us,
            p50_us,
            p95_us,
            max_us,
        })
    }

    pub fn capture_ocr(outcome: ErrorCode, elapsed: Duration) -> Self {
        Self(EventData::CaptureOcr { outcome, elapsed })
    }

    fn line(self, time: SystemTime) -> String {
        let unix_ms = time
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        match self.0 {
            EventData::Scroll(event) => event.line(unix_ms),
            EventData::Timing {
                id,
                stage,
                elapsed,
                interval,
            } => {
                let field = if interval {
                    "interval_us"
                } else {
                    "elapsed_us"
                };
                format!(
                    "timing unix_ms={unix_ms} id={id} stage={stage:?} {field}={}\n",
                    elapsed.as_micros()
                )
            }
            EventData::Update {
                stage,
                outcome,
                elapsed,
                bytes,
            } => {
                let stage = match stage {
                    UpdateStage::Check => "check",
                    UpdateStage::Download => "download",
                    UpdateStage::Verify => "verify",
                    UpdateStage::Apply => "apply",
                };
                format!(
                    "update unix_ms={unix_ms} stage={stage} elapsed_ms={} bytes={bytes} outcome={}\n",
                    elapsed.as_millis(),
                    outcome.key()
                )
            }
            EventData::Selection {
                stage,
                outcome,
                elapsed,
            } => format!(
                "selection unix_ms={unix_ms} stage={stage} elapsed_ms={} outcome={outcome}\n",
                elapsed.as_millis()
            ),
            EventData::Windows { count, elapsed } => format!(
                "capture unix_ms={unix_ms} stage=enumerate_windows count={count} elapsed_ms={}\n",
                elapsed.as_millis()
            ),
            EventData::Frames {
                id,
                count,
                avg_us,
                p50_us,
                p95_us,
                max_us,
            } => {
                let value = |rank| match rank {
                    Ok(value) => format!("={value}"),
                    Err(bound) => format!(">{bound}"),
                };
                let trace = id.map_or_else(String::new, |id| format!(" id={id}"));
                format!(
                    "capture unix_ms={unix_ms} stage=overlay_frames count={count} avg_us={avg_us} p50_us{} p95_us{} max_us={max_us}{trace}\n",
                    value(p50_us),
                    value(p95_us)
                )
            }
            EventData::CaptureOcr { outcome, elapsed } => format!(
                "capture unix_ms={unix_ms} stage=ocr elapsed_ms={} outcome={}\n",
                elapsed.as_millis(),
                outcome.key()
            ),
            EventData::Operation {
                kind,
                module,
                engine,
                count,
                elapsed,
                outcome,
            } => {
                let (subsystem, units) = match kind {
                    OperationKind::Ocr => ("ocr", "lines"),
                    OperationKind::Translate => ("translate", "chunks"),
                };
                let module = module.map_or("model_probe", module_key);
                let stage = if module == "silent-ocr" {
                    "ocr"
                } else {
                    "complete"
                };
                format!(
                    "{subsystem} unix_ms={unix_ms} stage={stage} module={module} engine={engine} {units}={count} elapsed_ms={} outcome={}\n",
                    elapsed.as_millis(),
                    outcome.key()
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection_diag;
    use bs_core::selection::GestureMiss;

    #[test]
    fn timings_distinguish_interval_and_milestone_without_user_data() {
        for (interval, field) in [(false, "elapsed_us"), (true, "interval_us")] {
            let line = Event(EventData::Timing {
                id: 11,
                stage: Stage::SelectionKeysHeld,
                elapsed: Duration::from_micros(202145),
                interval,
            })
            .line(SystemTime::UNIX_EPOCH);
            assert_eq!(
                line,
                format!("timing unix_ms=0 id=11 stage=SelectionKeysHeld {field}=202145\n")
            );
        }
    }

    #[test]
    fn silent_ocr_diagnostics_have_only_sanitized_metadata() {
        let event = Event(EventData::Operation {
            kind: OperationKind::Ocr,
            module: Some(ModuleId::SilentOcr),
            engine: bs_core::catalog::WINDOWS_NATIVE_OCR,
            count: 2,
            elapsed: Duration::from_millis(15),
            outcome: ErrorCode::Ok,
        });
        assert_eq!(
            event.line(SystemTime::UNIX_EPOCH),
            format!(
                "ocr unix_ms=0 stage=ocr module=silent-ocr engine={} lines=2 elapsed_ms=15 outcome=ok\n",
                bs_core::catalog::WINDOWS_NATIVE_OCR
            )
        );
    }

    #[test]
    fn gesture_no_match_reasons_are_serialized_as_fixed_tokens() {
        for (reason, token) in [
            (GestureMiss::MissingStart, "missing_start"),
            (GestureMiss::ShortDrag, "short_drag"),
            (GestureMiss::Modifier, "modifier"),
            (GestureMiss::WindowChanged, "window_changed"),
            (GestureMiss::Blocked, "blocked"),
            (GestureMiss::TargetUnavailable, "target_unavailable"),
            (GestureMiss::Incomplete, "incomplete"),
        ] {
            let line = selection_diag::gesture_miss_event(reason, Instant::now())
                .line(SystemTime::UNIX_EPOCH);
            let (prefix, outcome) = line.split_once(" outcome=").unwrap();
            let elapsed = prefix
                .strip_prefix("selection unix_ms=0 stage=gesture elapsed_ms=")
                .unwrap();
            assert!(elapsed.parse::<u128>().is_ok());
            assert_eq!(outcome, format!("no_match_{token}\n"));
        }
    }

    #[test]
    fn selection_logs_distinguish_empty_stale_and_unavailable() {
        for stage in [
            "uia_selection",
            "uia_selection_after_release",
            "edit_selection",
        ] {
            for outcome in ["empty", "stale", "unavailable", "range_changed"] {
                let line = selection_diag::event(stage, outcome, Instant::now())
                    .line(SystemTime::UNIX_EPOCH);
                assert!(line.contains(&format!(" stage={stage} ")));
                assert!(line.ends_with(&format!(" outcome={outcome}\n")));
            }
        }
    }

    #[test]
    fn selection_aborts_serialize_only_allowlisted_reason_tokens() {
        for (stage, token) in [
            ("acquire_target", "foreground_changed"),
            ("acquire_target", "native_focus_changed"),
            ("acquire_target", "self_window"),
            ("acquire", "cancelled"),
            ("hover_click", "superseded"),
            ("clipboard_copy_skip", "terminal"),
            ("clipboard_backup", "snapshot_too_large"),
            ("clipboard_inject", "partial"),
            ("clipboard_open", "busy_timeout"),
            ("clipboard_backup", "enumeration_failed"),
            ("clipboard_backup", "no_payload"),
            ("clipboard_backup", "marker_registration_failed"),
            ("clipboard_backup", "allocation_failed"),
            ("clipboard_read", "data_unavailable"),
            ("clipboard_read", "empty_format"),
            ("clipboard_read", "text_too_large"),
            ("clipboard_read", "lock_failed"),
            ("clipboard_restore", "sequence_changed"),
            ("clipboard_restore", "empty_failed"),
            ("clipboard_restore", "set_data_failed"),
            ("clipboard_read", "invalid_or_empty"),
            ("clipboard_deadline", "timeout"),
        ] {
            let line =
                selection_diag::event(stage, token, Instant::now()).line(SystemTime::UNIX_EPOCH);
            assert!(line.contains(&format!(" stage={stage} ")));
            assert!(line.ends_with(&format!(" outcome={token}\n")));
        }
        let line = selection_diag::event("acquire_target", "private window title", Instant::now())
            .line(SystemTime::UNIX_EPOCH);
        assert!(line.ends_with(" outcome=unknown\n"));
    }

    #[test]
    fn selection_stderr_is_opt_in_and_disk_failures_preserve_recent_events() {
        const CHILD: &str = "BABELSNAP_DIAGNOSTICS_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let root = tempfile::tempdir().unwrap();
            // A regular file in place of the directory is unwritable even for an admin.
            let blocked = root.path().join("logs");
            fs::File::create(&blocked).unwrap();
            let session = start(root.path()).unwrap();
            assert!(enabled());
            let sink = SINK.get().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !disk_write_failed() {
                assert!(Instant::now() < deadline);
                selection_diag::record("gesture", "allowed", Instant::now());
                record(|| Event::windows(1, Duration::ZERO));
                thread::sleep(Duration::from_millis(5));
            }
            for (stage, outcome) in [
                ("client_init", "ready"),
                ("client_ready", "ready"),
                ("provider", "ok"),
                ("popup_show", "shown"),
            ] {
                selection_diag::Timer::start().finish(stage, outcome);
            }
            stop(&mut sink.worker.lock().unwrap());
            for stage in ["client_init", "client_ready", "provider", "popup_show"] {
                assert!(recent().contains(&format!("stage={stage} elapsed_ms=")));
            }
            assert!(recent().contains("selection "));
            assert!(recent().contains("capture "));
            assert!(disk_write_failed());
            fs::remove_file(blocked).unwrap();
            clear().unwrap();
            assert!(!disk_write_failed());
            drop(session);
            return;
        }
        for echo in [false, true] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "diagnostics::tests::selection_stderr_is_opt_in_and_disk_failures_preserve_recent_events",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("BABELSNAP_DIAG_LOG", "1")
                .env_remove("BABELSNAP_SELECTION_LOG");
            if echo {
                child.env("BABELSNAP_SELECTION_LOG", "1");
            }
            let result = child.output().unwrap();
            assert!(result.status.success());
            let stderr = String::from_utf8(result.stderr).unwrap();
            if echo {
                assert!(!stderr.is_empty());
                assert!(stderr.lines().all(|line| {
                    line.starts_with("selection unix_ms=")
                        && [
                            ("gesture", "allowed"),
                            ("client_init", "ready"),
                            ("client_ready", "ready"),
                            ("provider", "ok"),
                            ("popup_show", "shown"),
                        ]
                        .iter()
                        .any(|(stage, outcome)| {
                            line.contains(&format!("stage={stage} elapsed_ms="))
                                && line.ends_with(&format!("outcome={outcome}"))
                        })
                }));
            } else {
                assert!(stderr.is_empty());
            }
        }
    }

    #[test]
    fn forced_mode_caps_disk_and_ring_and_ignores_unapproved_labels() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");
        fs::create_dir_all(&directory).unwrap();
        fs::File::create(directory.join("diagnostics.log"))
            .unwrap()
            .set_len(MAX_BYTES)
            .unwrap();
        let session = initialize(root.path(), true, false).unwrap();
        set_developer(root.path(), false).unwrap();
        assert!(enabled());
        let path = path().unwrap();

        let sink = SINK.get().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !recent().contains("stage=unknown elapsed_ms=") {
            assert!(Instant::now() < deadline);
            selection_diag::record(
                "private clipboard fixture",
                "secret fixture",
                Instant::now(),
            );
            thread::sleep(Duration::from_millis(5));
        }
        for count in 1..=MAX_LINES {
            // Use the writer directly to verify capacity independently of producer backpressure.
            sink.write(Entry {
                generation: 0,
                time: SystemTime::UNIX_EPOCH,
                event: Event::windows(count, Duration::ZERO),
            });
        }
        // Drain the queue so other platform tests cannot insert records while checking Clear.
        stop(&mut sink.worker.lock().unwrap());
        let disk = fs::read_to_string(path).unwrap();
        assert!(disk.contains("stage=unknown elapsed_ms="));
        assert!(!disk.contains("private clipboard fixture"));
        assert!(!disk.contains("secret fixture"));
        assert!(disk.len() < MAX_BYTES as usize);
        assert_eq!(recent().lines().count(), MAX_LINES);
        clear().unwrap();
        assert_eq!(recent(), "");
        assert_eq!(fs::metadata(path).unwrap().len(), 0);

        // An in-flight packet queued before Clear must not revive the old data.
        sink.write(Entry {
            generation: 0,
            time: SystemTime::UNIX_EPOCH,
            event: Event::windows(9, Duration::ZERO),
        });
        assert_eq!(fs::metadata(path).unwrap().len(), 0);
        drop(session);
        assert!(!enabled());
    }
}
