//! A snapshot is taken on the export thread, never on a producer or the UI thread.
use super::*;
use std::io::Read;

const BACKUPS: usize = 3;
const UNSAVED: usize = 1024;
const HIGHLIGHTS: usize = 24;

#[derive(Default)]
pub(super) struct History {
    unsaved: VecDeque<String>,
    evicted: u64,
    last_error: Option<(ErrorCode, Detail)>,
    errors: VecDeque<String>,
}

#[cfg(test)]
mod tests;

impl History {
    pub(super) fn observe(&mut self, line: &str) {
        if report::level(line) == "ERROR" {
            if self.errors.len() == HIGHLIGHTS {
                self.errors.pop_front();
            }
            self.errors.push_back(line.to_owned());
        }
    }
    pub(super) fn missed(&mut self, line: &str, error: &io::Error) {
        if self.unsaved.len() == UNSAVED {
            self.unsaved.pop_front();
            self.evicted += 1;
        }
        self.unsaved.push_back(line.to_owned());
        self.last_error = Some((ErrorCode::io(error), Detail::io(error)));
    }
}

fn segment(sink: &Sink, number: usize) -> PathBuf {
    if number == 0 {
        sink.path.clone()
    } else {
        sink.path.with_extension(format!("log.{number}"))
    }
}

/// Save As filters do not prevent typing the name of a live or rotated log.
/// Resolve the directory even if this particular backup has not been created yet.
pub fn is_log_file(destination: &Path) -> bool {
    let Some(sink) = SINK.get() else { return false };
    let target = destination
        .canonicalize()
        .unwrap_or_else(|_| destination.to_owned());
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let reserved = (0..=BACKUPS).any(|n| {
        segment(sink, n).file_name().is_some_and(|file| {
            name.trim_end_matches([' ', '.'])
                .eq_ignore_ascii_case(&file.to_string_lossy())
        })
    });
    reserved && target.parent().is_some_and(|dir| {
        dir == sink.directory() || matches!((dir.canonicalize(),sink.directory().canonicalize()),
            (Ok(a),Ok(b)) if a==b || (cfg!(windows) && a.as_os_str().eq_ignore_ascii_case(b.as_os_str())))
    })
}

pub(super) fn clear_files(sink: &Sink) -> io::Result<()> {
    for n in (1..=BACKUPS).rev() {
        if let Err(error) = fs::remove_file(segment(sink, n))
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    match OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&sink.path)
    {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(super) fn append(sink: &Sink, line: &str) -> io::Result<()> {
    fs::create_dir_all(sink.directory())?;
    let open = || {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&sink.path)
    };
    let mut file = open()?;
    if file.metadata()?.len() + line.len() as u64 > MAX_BYTES {
        drop(file);
        // A Windows viewer can allow appends while denying rename. Check every
        // segment before shifting any backup so retries cannot erase history.
        #[cfg(windows)]
        let _guards = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::DELETE;
            let mut guards = Vec::new();
            for n in 0..=BACKUPS {
                match OpenOptions::new()
                    .access_mode(DELETE)
                    .open(segment(sink, n))
                {
                    Ok(handle) => guards.push(handle),
                    Err(e) if n > 0 && e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            guards
        };
        for n in (0..BACKUPS).rev() {
            if let Err(error) = fs::rename(segment(sink, n), segment(sink, n + 1))
                && (n == 0 || error.kind() != io::ErrorKind::NotFound)
            {
                return Err(error);
            }
        }
        file = open()?;
    }
    file.write_all(line.as_bytes())
}

#[derive(Default)]
pub struct Archive {
    pub logs: String,
    pub errors: String,
    pub dropped: u64,
    pub evicted: u64,
    pub skipped: usize,
    pub unreadable: usize,
    pub unsaved: usize,
    pub recovered: usize,
    pub write_error: Option<String>,
    pub forced: bool,
}

pub fn archive() -> io::Result<Archive> {
    let Some(sink) = SINK.get() else {
        return Ok(Archive::default());
    };
    // Barrier includes all accepted entries. Never wait with the producer lock held.
    let sender = sink
        .worker
        .read()
        .expect("diagnostics worker poisoned")
        .as_ref()
        .map(|worker| worker.sender.clone());
    if let Some(sender) = sender {
        let (done, wait) = mpsc::channel();
        sender
            .send(Message::Flush(done))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        drop(sender);
        wait.recv().map_err(|_| io::ErrorKind::BrokenPipe)?;
    }
    let history = sink.output.lock().expect("diagnostics output poisoned");
    let mut result = Archive {
        forced: sink.forced,
        dropped: sink.dropped.load(Relaxed),
        evicted: history.evicted,
        unsaved: history.unsaved.len(),
        write_error: history
            .last_error
            .map(|(code, detail)| format!("{}{detail}", code.key())),
        ..Archive::default()
    };
    let segments = (0..=BACKUPS)
        .rev()
        .map(|n| read_segment(&segment(sink, n)))
        .collect::<Vec<_>>();
    let recent = sink
        .lines
        .lock()
        .expect("diagnostics lines poisoned")
        .clone();
    let unsaved = history.unsaved.clone();
    let highlights = history.errors.clone();
    drop(history);
    for segment in segments {
        match segment {
            Ok(bytes) => {
                for raw in bytes.split_inclusive(|&b| b == b'\n') {
                    if raw.len() <= 1024
                        && let Ok(line) = std::str::from_utf8(raw)
                        && valid(line)
                    {
                        result.logs.push_str(line);
                    } else {
                        result.skipped += 1;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => result.unreadable += 1,
        }
    }
    if !unsaved.is_empty() {
        result.logs.push_str("\nUnsaved events (memory)\n");
        for line in &unsaved {
            result.logs.push_str(line);
        }
    }
    // A segment can become unreadable or disappear after a successful append.
    // Count occurrences, as two legitimate events can share the same millisecond.
    let mut missing = std::collections::HashMap::new();
    for line in &recent {
        *missing.entry(line.as_str()).or_insert(0usize) += 1;
    }
    for line in result.logs.split_inclusive('\n') {
        if let Some(count) = missing.get_mut(line) {
            *count = count.saturating_sub(1);
        }
    }
    for line in &recent {
        if let Some(count) = missing.get_mut(line.as_str())
            && *count > 0
        {
            if result.recovered == 0 {
                result.logs.push_str("\nRecovered events (memory)\n");
            }
            result.logs.push_str(line);
            result.recovered += 1;
            *count -= 1;
        }
    }
    let mut errors = result
        .logs
        .split_inclusive('\n')
        .filter(|line| report::level(line) == "ERROR")
        .rev()
        .take(HIGHLIGHTS)
        .collect::<Vec<_>>();
    errors.reverse();
    // Keep errors from the live session even if noisy events have rotated them out.
    for line in &highlights {
        if !errors.contains(&line.as_str()) {
            errors.push(line);
        }
    }
    errors.sort_by_key(|line| {
        line.split_ascii_whitespace()
            .find_map(|field| field.strip_prefix("unix_ms=")?.parse::<u64>().ok())
    });
    result.errors = errors[errors.len().saturating_sub(HIGHLIGHTS)..].concat();
    Ok(result)
}

fn read_segment(path: &Path) -> io::Result<Vec<u8>> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

// Never copy arbitrary text from a log directory. Legacy records have no UTC,
// level or session fields. Each value must belong to its field's vocabulary.
fn valid(line: &str) -> bool {
    let Some(line) = line.strip_suffix('\n') else {
        return false;
    };
    let mut fields = line.split(' ');
    if !matches!(
        fields.next(),
        Some(
            "diagnostic"
                | "timing"
                | "update"
                | "selection"
                | "capture"
                | "scroll"
                | "translate"
                | "ocr"
                | "vision"
                | "download"
        )
    ) {
        return false;
    }
    let selection = line.starts_with("selection ");
    const SELECTION_FIELDS: [&str; 8] = [
        "unix_ms",
        "utc",
        "level",
        "session",
        "stage",
        "elapsed_ms",
        "id",
        "outcome",
    ];
    let mut seen = [false; SELECTION_FIELDS.len()];
    let mut timed = false;
    let mut staged = false;
    for field in fields {
        let Some((key, value)) = field.split_once(['=', '>']) else {
            return false;
        };
        if selection {
            // Display metrics are generated for the header only. Never import
            // them or unrelated fields from a file, even with numeric values.
            let Some(index) = SELECTION_FIELDS.iter().position(|&name| name == key) else {
                return false;
            };
            if seen[index] || field.contains('>') {
                return false;
            }
            seen[index] = true;
        }
        let allowed = match key {
            "stage" if selection => {
                staged = true;
                crate::selection_diag::stage_key(value) == value
            }
            "outcome" if selection => crate::selection_diag::outcome_key(value) == value,
            "id" if selection => {
                value.bytes().all(|b| b.is_ascii_digit())
                    && value.parse::<u64>().is_ok_and(|id| id != 0)
            }
            "unix_ms" => {
                timed = true;
                value.parse::<u64>().is_ok()
            }
            "stage" => {
                staged = true;
                Stage::known(value)
                    || crate::selection_diag::stage_key(value) == value
                    || matches!(
                        value,
                        "start"
                            | "summary"
                            | "no_overlap"
                            | "complete"
                            | "enumerate_windows"
                            | "overlay_frames"
                            | "ocr"
                            | "check"
                            | "download"
                            | "verify"
                            | "apply"
                    )
            }
            "outcome" => {
                ErrorCode::known(value) || crate::selection_diag::outcome_key(value) == value
            }
            "engine" => known_engine(value),
            "module" => {
                matches!(value, "model_probe" | "model_pool")
                    || bs_core::LabsCatalog::all()
                        .iter()
                        .any(|f| module_key(f.id) == value)
            }
            "backend" => matches!(value, "gdi" | "dxgi"),
            "level" => matches!(value, "INFO" | "WARN" | "ERROR"),
            "component" => matches!(
                value,
                "App"
                    | "Core"
                    | "Storage"
                    | "Platform"
                    | "Providers"
                    | "Ocr"
                    | "Capture"
                    | "Docs"
                    | "Other"
            ),
            "fallback" => matches!(
                value,
                "region_outside_output"
                    | "detached_output"
                    | "rotated_output"
                    | "empty_region"
                    | "remote_session"
                    | "factory"
                    | "no_output"
                    | "enum_adapters"
                    | "enum_outputs"
                    | "output_desc"
                    | "output_desc1"
                    | "unsupported_color_space"
                    | "output6"
                    | "output1"
                    | "create_device"
                    | "missing_device"
                    | "duplicate_output"
                    | "duplication_rotation"
                    | "duplication_format"
                    | "output_resized"
                    | "create_staging"
                    | "missing_staging"
                    | "missing_context"
                    | "acquire_frame"
                    | "release_frame"
                    | "missing_resource"
                    | "desktop_texture"
                    | "map_staging"
                    | "invalid_mapped_rows"
            ),
            "hresult" | "trigger" => value
                .strip_prefix("0x")
                .is_some_and(|v| v.len() == 8 && v.bytes().all(|b| b.is_ascii_hexdigit())),
            "utc" => {
                value.len() == 24
                    && value
                        .bytes()
                        .zip(b"0000-00-00T00:00:00.000Z")
                        .all(|(v, &m)| {
                            if m == b'0' {
                                v.is_ascii_digit()
                            } else {
                                v == m
                            }
                        })
            }
            "exit" => value == "signal" || value.parse::<i32>().is_ok(),
            "os" | "sqlite" | "w" | "h" => value.parse::<i32>().is_ok(),
            "http" => value
                .parse::<u16>()
                .is_ok_and(|status| (100..=599).contains(&status)),
            "id" | "index" | "line" | "column" | "session" | "elapsed_ms" | "elapsed_us"
            | "interval_us" | "count" | "bytes" | "avg_us" | "p50_us" | "p95_us" | "max_us"
            | "images" | "packages" | "chunks" | "lines" | "height" | "capture_us" | "match_us"
            | "queue" | "compacted" | "frames" | "matched" | "stationary" | "no_overlap"
            | "capture_p50_us" | "capture_p95_us" | "match_p50_us" | "match_p95_us" => {
                value.parse::<u128>().is_ok()
            }
            _ => false,
        };
        if !allowed {
            return false;
        }
    }
    timed && staged
}

fn known_engine(value: &str) -> bool {
    static KNOWN: OnceLock<Vec<String>> = OnceLock::new();
    value == "unknown"
        || value == bs_core::catalog::WINDOWS_NATIVE_OCR
        || ProviderRegistry::all().iter().any(|d| d.key == value)
        || KNOWN
            .get_or_init(|| {
                ModelPoolCatalog::default_assets()
                    .into_iter()
                    .map(|a| a.id)
                    .collect()
            })
            .iter()
            .any(|id| id == value)
}
