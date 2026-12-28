//! Process-wide, opt-in diagnostics. Producers enqueue metadata without waiting for disk I/O.
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

mod archive;
mod display;
mod report;
pub use archive::{Archive, archive, is_log_file};
pub use display::display_summary;
pub use report::{Detail, ErrorCode, Stage};

use bs_core::{ModelAsset, ModelPoolCatalog, ModuleId, ProviderRegistry};

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_LINES: usize = 200;
static ENABLED: AtomicBool = AtomicBool::new(false);
static SINK: OnceLock<Sink> = OnceLock::new();

struct Sink {
    path: PathBuf,
    forced: bool,
    verbose_selection: bool,
    disk_write_failed: AtomicBool,
    // Concurrent producers share the sender. Only session changes need exclusivity.
    worker: RwLock<Option<Worker>>,
    lines: Mutex<VecDeque<String>>,
    output: Mutex<archive::History>,
    dropped: AtomicU64,
    session: AtomicU64,
    generation: AtomicU64,
    revision: AtomicU64,
}

struct Worker {
    sender: SyncSender<Message>,
    previous: std::sync::Arc<PanicHook>,
    thread: JoinHandle<()>,
}

enum Message {
    Record(Entry),
    Flush(mpsc::Sender<()>),
}

type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync>;

struct Entry {
    generation: u64,
    time: SystemTime,
    event: Event,
}

pub struct Session;

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(sink) = SINK.get() {
            let mut worker = sink.worker.write().expect("diagnostics worker poisoned");
            ENABLED.store(false, Relaxed);
            stop(&mut worker);
        }
    }
}

pub fn start(data_root: &Path) -> io::Result<Session> {
    let enabled = |key| std::env::var_os(key).as_deref() == Some("1".as_ref());
    let verbose_selection = enabled("BABELSNAP_SELECTION_LOG");
    initialize(data_root, enabled("BABELSNAP_DIAG_LOG"), verbose_selection)
}

fn initialize(data_root: &Path, forced: bool, verbose_selection: bool) -> io::Result<Session> {
    SINK.set(Sink {
        path: log_path(data_root),
        forced: forced || verbose_selection,
        verbose_selection,
        disk_write_failed: AtomicBool::new(false),
        worker: RwLock::new(None),
        lines: Mutex::new(VecDeque::new()),
        output: Mutex::default(),
        dropped: AtomicU64::new(0),
        session: AtomicU64::new(0),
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
    let mut worker = sink.worker.write().expect("diagnostics worker poisoned");
    if wanted && worker.is_none() {
        let (sender, receiver) = mpsc::sync_channel::<Message>(1024);
        let thread = thread::Builder::new()
            .name("babelsnap-diagnostics".into())
            .spawn(move || {
                while let Ok(message) = receiver.recv() {
                    match message {
                        Message::Record(entry) => sink.write(entry),
                        Message::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })?;
        let previous = std::sync::Arc::new(std::panic::take_hook());
        let delegate = previous.clone();
        std::panic::set_hook(Box::new(move |info| {
            // Never inspect the payload, thread name or full source path.
            if enabled()
                && let Some(location) = info.location()
            {
                Trace::start().report(
                    Stage::Panic,
                    ErrorCode::Failed,
                    Detail::Location {
                        line: location.line(),
                        column: location.column(),
                        component: report::component(location.file()),
                    },
                );
            }
            delegate(info);
        }));
        sink.session.store(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64,
            Relaxed,
        );
        *worker = Some(Worker {
            sender,
            thread,
            previous,
        });
        ENABLED.store(true, Relaxed);
        drop(worker);
        Trace::start().outcome(Stage::Diagnostics, ErrorCode::Started);
    } else if !wanted && worker.is_some() {
        ENABLED.store(false, Relaxed);
        stop(&mut worker);
    }
    Ok(())
}

fn stop(worker: &mut Option<Worker>) {
    if let Some(Worker {
        sender,
        thread,
        previous,
    }) = worker.take()
    {
        if !thread::panicking() {
            drop(std::panic::take_hook());
            match std::sync::Arc::try_unwrap(previous) {
                Ok(hook) => std::panic::set_hook(hook),
                Err(hook) => std::panic::set_hook(Box::new(move |info| hook(info))),
            }
        }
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
    let mut output = sink.output.lock().expect("diagnostics output poisoned");
    if let Err(error) = archive::clear_files(sink) {
        sink.disk_write_failed.store(true, Relaxed);
        sink.revision.fetch_add(1, Relaxed);
        return Err(error);
    }
    *output = archive::History::default();
    sink.dropped.store(0, Relaxed);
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
        let mut output = self.output.lock().expect("diagnostics output poisoned");
        if entry.generation != self.generation.load(Relaxed) {
            return;
        }
        let echo = self.verbose_selection && matches!(entry.event.0, EventData::Selection { .. });
        let line = entry.event.line(entry.time);
        if echo {
            let _ = io::stderr().write_all(line.as_bytes());
        }
        // A later successful write cannot restore events missed by the file.
        let line = report::decorate(line, entry.time, self.session.load(Relaxed));
        output.observe(&line);
        if let Err(error) = archive::append(self, &line) {
            output.missed(&line, &error);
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

#[inline]
pub fn record(event: impl FnOnce() -> Event) {
    if enabled() {
        enqueue(event());
    }
}

fn enqueue(event: Event) {
    if let EventData::Selection { stage, outcome, .. } = &event.0
        && crate::selection_diag::routine(stage, outcome)
        && !SINK.get().is_some_and(|sink| sink.verbose_selection)
    {
        return;
    }
    if let Some(sink) = SINK.get()
        && let Ok(worker) = sink.worker.try_read()
        && let Some(worker) = worker.as_ref()
        && worker
            .sender
            .try_send(Message::Record(Entry {
                generation: sink.generation.load(Relaxed),
                time: SystemTime::now(),
                event,
            }))
            .is_ok()
    {
        return;
    }
    if let Some(sink) = SINK.get() {
        sink.dropped.fetch_add(1, Relaxed);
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
    Vision,
    Download,
}

pub struct Operation {
    trace: Trace,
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
        Self::start_traced(Trace::since(started), kind, module, started)
    }

    pub fn start_traced(
        trace: Trace,
        kind: OperationKind,
        module: Option<ModuleId>,
        started: Instant,
    ) -> Option<Self> {
        enabled().then_some(Self {
            trace,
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
                id: self.trace.id(),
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

pub struct Event(EventData);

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

    /// A new user action may refer to a result produced before diagnostics were enabled.
    pub fn or_start(self) -> Self {
        if self.0.is_some() {
            self
        } else {
            Self::start()
        }
    }

    fn id(self) -> u64 {
        self.0.map_or(0, |(id, _)| id)
    }

    pub fn outcome(self, stage: Stage, outcome: ErrorCode) {
        self.report(stage, outcome, Detail::None);
    }

    pub fn report(self, stage: Stage, outcome: ErrorCode, detail: Detail) {
        if let Some((id, start)) = self.0 {
            record(|| {
                Event(EventData::Report {
                    id,
                    stage,
                    elapsed: start.elapsed(),
                    outcome,
                    detail,
                })
            });
        }
    }

    pub fn io(self, stage: Stage, error: &io::Error) {
        self.report(stage, ErrorCode::io(error), Detail::io(error));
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
    Report {
        id: u64,
        stage: Stage,
        elapsed: Duration,
        outcome: ErrorCode,
        detail: Detail,
    },
    Scroll(ScrollEvent),
    Timing {
        id: u64,
        stage: Stage,
        elapsed: Duration,
        interval: bool,
    },
    Update {
        id: u64,
        stage: UpdateStage,
        outcome: ErrorCode,
        elapsed: Duration,
        bytes: u64,
    },
    Selection {
        id: Option<u64>,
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
        id: u64,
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
        Self::update_traced(Trace::start(), stage, outcome, elapsed, bytes)
    }

    pub fn update_traced(
        trace: Trace,
        stage: UpdateStage,
        outcome: ErrorCode,
        elapsed: Duration,
        bytes: u64,
    ) -> Self {
        Self(EventData::Update {
            id: trace.id(),
            stage,
            outcome,
            elapsed,
            bytes,
        })
    }

    pub(crate) fn selection(
        trace: Trace,
        stage: &'static str,
        outcome: &'static str,
        elapsed: Duration,
    ) -> Self {
        Self(EventData::Selection {
            id: trace.0.map(|(id, _)| id),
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
            EventData::Report {
                id,
                stage,
                elapsed,
                outcome,
                detail,
            } => format!(
                "diagnostic unix_ms={unix_ms} id={id} stage={stage:?} elapsed_ms={}{} outcome={}\n",
                elapsed.as_millis(),
                detail,
                outcome.key()
            ),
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
                id,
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
                    "update unix_ms={unix_ms} stage={stage} elapsed_ms={} bytes={bytes} id={id} outcome={}\n",
                    elapsed.as_millis(),
                    outcome.key()
                )
            }
            EventData::Selection {
                id,
                stage,
                outcome,
                elapsed,
            } => {
                let trace = id.map_or_else(String::new, |id| format!(" id={id}"));
                format!(
                    "selection unix_ms={unix_ms} stage={stage} elapsed_ms={}{trace} outcome={outcome}\n",
                    elapsed.as_millis()
                )
            }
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
                id,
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
                    OperationKind::Vision => ("vision", "images"),
                    OperationKind::Download => ("download", "packages"),
                };
                let module = if matches!(kind, OperationKind::Download) {
                    "model_pool"
                } else {
                    module.map_or("model_probe", module_key)
                };
                let stage = if module == "silent-ocr" {
                    "ocr"
                } else {
                    "complete"
                };
                format!(
                    "{subsystem} unix_ms={unix_ms} stage={stage} module={module} engine={engine} {units}={count} elapsed_ms={} id={id} outcome={}\n",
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
            id: 17,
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
                "ocr unix_ms=0 stage=ocr module=silent-ocr engine={} lines=2 elapsed_ms=15 id=17 outcome=ok\n",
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
                let line = selection_diag::event(Trace::default(), stage, outcome, Instant::now())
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
            let line = selection_diag::event(Trace::default(), stage, token, Instant::now())
                .line(SystemTime::UNIX_EPOCH);
            assert!(line.contains(&format!(" stage={stage} ")));
            assert!(line.ends_with(&format!(" outcome={token}\n")));
        }
        let line = selection_diag::event(
            Trace::default(),
            "acquire_target",
            "private window title",
            Instant::now(),
        )
        .line(SystemTime::UNIX_EPOCH);
        assert!(line.ends_with(" outcome=unknown\n"));
    }

    #[test]
    fn selection_noise_is_opt_in_and_worker_scopes_restore_the_previous_trace() {
        const CHILD: &str = "BS_SELECTION_DIAG_CHILD";
        let Some(verbose) = std::env::var_os(CHILD) else {
            for verbose in ["0", "1"] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", thread::current().name().unwrap()])
                    .env(CHILD, verbose)
                    .env_remove("BABELSNAP_DIAG_LOG")
                    .env_remove("BABELSNAP_SELECTION_LOG");
                if verbose == "1" {
                    child.env("BABELSNAP_SELECTION_LOG", "1");
                }
                let output = child.output().unwrap();
                assert!(
                    output.status.success()
                        && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                    "{output:?}"
                );
                let stderr = String::from_utf8(output.stderr).unwrap();
                assert_eq!(stderr.contains("no_match_short_drag"), verbose == "1");
            }
            return;
        };
        let verbose = verbose == "1";
        let root = tempfile::tempdir().unwrap();
        let _session = start(root.path()).unwrap();
        set_developer(root.path(), true).unwrap();
        let now = Instant::now();
        selection_diag::Timer::start().finish_with("window_blacklist", || "allowed");
        selection_diag::record("gesture", "target_unavailable", now);
        for reason in [
            GestureMiss::MissingStart,
            GestureMiss::ShortDrag,
            GestureMiss::Modifier,
            GestureMiss::WindowChanged,
            GestureMiss::TargetUnavailable,
            GestureMiss::Incomplete,
        ] {
            selection_diag::gesture_miss(reason, now);
        }
        let noise = archive().unwrap();
        assert_eq!(
            noise.logs.matches("selection ").count(),
            if verbose { 8 } else { 0 }
        );
        assert_eq!(noise.dropped, 0);
        assert_eq!(recent().contains("level=WARN"), verbose);
        selection_diag::Timer::start().finish("window_blacklist", "blocked");
        selection_diag::record("gesture", "hold_modifier_drag", now);
        selection_diag::record("gesture", "superseded", now);
        let first = Trace::start();
        let second = Trace::start();
        #[cfg(windows)]
        {
            // Stop at the native target check, before UIA or clipboard access.
            let sample = crate::SelectionSample {
                target: crate::SelectionTarget { window: 0, pid: 0 },
                input: bs_core::selection::SelectionInput::Hotkey,
                time: now,
                point: Default::default(),
                clipboard_sequence: 0,
                focus: None,
            };
            crate::SelectionSource::UiaOnly
                .acquire_with_progress(
                    sample,
                    bs_core::SelectionTriggerMode::SelectThenHotkey,
                    &|| true,
                    first,
                    |_| {},
                    |_| {},
                )
                .unwrap();
            let logs = archive().unwrap().logs;
            assert!(
                logs.lines()
                    .any(|line| line.contains("stage=acquire_target ")
                        && line.contains(&format!(" id={} ", first.id()))
                        && line.ends_with("outcome=cancelled"))
            );
        }
        let timer = selection_diag::with_trace_sync(first, || {
            selection_diag::record("acquire_target", "target_unavailable", now);
            selection_diag::with_trace_sync(second, || {
                selection_diag::Timer::start().finish("uia_init", "unavailable");
            });
            selection_diag::Timer::start()
        });
        timer.finish("clipboard_restore", "failed");
        selection_diag::record("gesture", "interrupted", now);
        let archive = archive().unwrap();
        assert_eq!((archive.skipped, archive.recovered), (0, 0));
        assert!(
            archive
                .logs
                .lines()
                .any(|line| line.contains("stage=acquire_target ")
                    && line.contains("level=WARN ")
                    && line.ends_with("outcome=target_unavailable"))
        );
        for outcome in ["blocked", "hold_modifier_drag", "superseded", "interrupted"] {
            assert!(archive.logs.lines().any(
                |line| line.ends_with(&format!("outcome={outcome}")) && !line.contains(" id=")
            ));
        }
        for (stage, trace) in [
            ("acquire_target", first),
            ("uia_init", second),
            ("clipboard_restore", first),
        ] {
            assert!(
                archive
                    .logs
                    .lines()
                    .any(|line| line.contains(&format!("stage={stage} "))
                        && line.contains(&format!(" id={} ", trace.id())))
            );
        }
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
            stop(&mut sink.worker.write().unwrap());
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
        stop(&mut sink.worker.write().unwrap());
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
