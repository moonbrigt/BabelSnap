//! Closed vocabulary shared by the writer and the on-disk reader.
use std::{fmt, io, time::SystemTime};

macro_rules! stages {
    ($($stage:ident,)*) => {
        #[derive(Clone, Copy, Debug)]
        pub enum Stage { $($stage,)* }
        impl Stage {
            pub(super) fn known(value: &str) -> bool {
                matches!(value, $(stringify!($stage))|*)
            }
        }
    };
}

stages! {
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
    UiaTextPattern, UiaDocument, UiaSelection, UiaRangeCount, UiaRangeElement, UiaEndpoints, UiaText,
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
    Diagnostics, Shutdown, Panic, ExportLogs, SaveDialog, Tray,
    NetworkConnect, NetworkDecode, NetworkBuild, ProviderOutput, TranslationChunk,
    DocumentSubmit, DocumentRun, DocumentCleanup, DocumentExport, OfficeExtract, OfficeRefill,
    PdfExtract, PdfRefill, ImagePipeline, ImageRender,
    ModelSpawn, ModelExit, ModelHealth, ModelStop, ModelDownload, DownloadTransfer,
    OcrFallback, OcrUnload, NativeOcr, ShortcutRegister, ShortcutProbe, SilentOcrDelivery,
    CaptureShortcut, SilentShortcut, SelectionShortcut, ScrollShortcut,
    HistoryQuery, HistoryClear, HistoryDelete, HistoryPurge, HistoryLink, ResultExport,
    SettingsWrite, SettingsRecovery, Configuration, CaptureWork, CaptureScroll, CaptureExport, ImageOpen, DocumentHistory,
    SelectionUpdate, UpdateDownload, UpdateCheck,
}

macro_rules! codes {
    ($($name:ident => $key:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ErrorCode { $($name,)* }
        impl ErrorCode {
            pub(super) fn key(self) -> &'static str {
                match self { $(Self::$name => $key,)* }
            }
            pub(super) fn known(value: &str) -> bool {
                matches!(value, $($key)|*)
            }
        }
    };
}
codes! {
    Ok => "ok", Empty => "empty", Validation => "validation",
    ConfirmationRequired => "confirmation_required", Unauthorized => "unauthorized",
    RateLimited => "rate_limited", PayloadTooLarge => "payload_too_large",
    Timeout => "timeout", Network => "network", Upstream => "upstream",
    NotInstalled => "not_installed", Storage => "storage", Config => "config",
    Failed => "failed", Started => "started", Cancelled => "cancelled",
    Io => "io", Busy => "busy", Conflict => "conflict", Checksum => "checksum",
    InvalidResponse => "invalid_response", InvalidOutput => "invalid_output",
    Sqlite => "sqlite", Json => "json", CredentialStore => "credential_store",
    InvalidBinding => "invalid_binding", InvalidEndpoint => "invalid_endpoint",
    InvalidImage => "invalid_image", InvalidOffice => "invalid_office",
    PdfBudget => "pdf_budget", PdfExtract => "pdf_extract", PdfRefill => "pdf_refill",
    Worker => "worker", Fallback => "fallback", Unavailable => "unavailable",
    Exited => "exited", Recovered => "recovered", Permission => "permission",
    NotFound => "not_found", DiskFull => "disk_full", Unsupported => "unsupported",
}

/// No string variant: even error messages from OS APIs can contain user data.
#[derive(Clone, Copy, Debug)]
pub enum Detail {
    None,
    Http(u16),
    Os(i32),
    Hresult(i32),
    Exit(Option<i32>),
    Sqlite(i32),
    Index(usize),
    Location {
        component: Component,
        line: u32,
        column: u32,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum Component {
    App,
    Core,
    Storage,
    Platform,
    Providers,
    Ocr,
    Capture,
    Docs,
    Other,
}

pub(super) fn component(file: &str) -> Component {
    for segment in file.split(['/', '\\']) {
        match segment {
            "bs-app" => return Component::App,
            "bs-core" => return Component::Core,
            "bs-storage" => return Component::Storage,
            "bs-platform" => return Component::Platform,
            "bs-providers" => return Component::Providers,
            "bs-ocr" => return Component::Ocr,
            "bs-capture" => return Component::Capture,
            "bs-docs" => return Component::Docs,
            _ => {}
        }
    }
    Component::Other
}

impl Detail {
    pub fn io(error: &io::Error) -> Self {
        error.raw_os_error().map_or(Self::None, Self::Os)
    }
}

impl ErrorCode {
    pub fn io(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::PermissionDenied => Self::Permission,
            io::ErrorKind::StorageFull => Self::DiskFull,
            io::ErrorKind::TimedOut => Self::Timeout,
            io::ErrorKind::AlreadyExists => Self::Conflict,
            _ => Self::Io,
        }
    }
}

impl fmt::Display for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => Ok(()),
            Self::Http(code) => write!(f, " http={code}"),
            Self::Os(code) => write!(f, " os={code}"),
            Self::Hresult(code) => write!(f, " hresult=0x{code:08X}"),
            Self::Exit(Some(code)) => write!(f, " exit={code}"),
            Self::Exit(None) => f.write_str(" exit=signal"),
            Self::Sqlite(code) => write!(f, " sqlite={code}"),
            Self::Index(index) => write!(f, " index={index}"),
            Self::Location {
                component,
                line,
                column,
            } => write!(f, " component={component:?} line={line} column={column}"),
        }
    }
}

pub(super) fn level(line: &str) -> &'static str {
    let outcome = line
        .split_ascii_whitespace()
        .find_map(|field| field.strip_prefix("outcome="));
    match outcome {
        Some("ok" | "started" | "cancelled") => "INFO",
        Some("unavailable") if line.starts_with("selection ") => "WARN",
        Some("fallback" | "recovered" | "empty" | "busy" | "conflict") => "WARN",
        Some(code)
            if ErrorCode::known(code) || code.ends_with("failed") || code.ends_with("timeout") =>
        {
            "ERROR"
        }
        Some("partial" | "data_unavailable" | "target_unavailable") => "WARN",
        _ if line.contains(" fallback=") || line.contains(" stage=no_overlap ") => "WARN",
        _ => "INFO",
    }
}

// UTC civil date from Unix days using March-based Gregorian 400-year eras.
fn timestamp(ms: u64) -> String {
    let days = ms / 86_400_000 + 719468;
    let era = days / 146097;
    let day = days % 146097;
    let year = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let doy = day - (365 * year + year / 4 - year / 100);
    let month = (5 * doy + 2) / 153;
    let date = doy - (153 * month + 2) / 5 + 1;
    let year = year + era * 400 + u64::from(month >= 10);
    let month = (month + 2) % 12 + 1;
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.{:03}Z",
        ms / 3_600_000 % 24,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

pub(super) fn decorate(mut line: String, time: SystemTime, session: u64) -> String {
    let ms = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let pos = line.find(" outcome=").unwrap_or(line.len() - 1);
    line.insert_str(
        pos,
        &format!(
            " utc={} level={} session={session}",
            timestamp(ms),
            level(&line)
        ),
    );
    line
}

#[cfg(test)]
mod tests {
    #[test]
    fn unavailable_probe_is_a_warning_only_for_selection() {
        for (kind, stage, expected) in [
            ("selection", "uia_selection", "WARN"),
            ("diagnostic", "NativeOcr", "ERROR"),
            ("ocr", "complete", "ERROR"),
            ("update", "check", "ERROR"),
        ] {
            let line = format!("{kind} unix_ms=1 stage={stage} outcome=unavailable\n");
            assert_eq!(super::level(&line), expected, "{kind}");
        }
    }

    #[test]
    fn utc_dates() {
        assert_eq!(super::timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::timestamp(1709251199999), "2024-02-29T23:59:59.999Z");
    }
}
