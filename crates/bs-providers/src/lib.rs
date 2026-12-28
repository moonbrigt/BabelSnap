mod adapters;
pub mod discovery;
pub mod downloads;
pub mod error;
mod format_args;
pub use format_args::format_arguments_changed;
pub mod http;
pub mod local_llama;
pub mod ocr;
mod router;
pub mod signing;
pub mod update;

pub use discovery::{ModelDiscoveryService, RemoteModelsResult};
pub use downloads::{ModelDownloadError, ModelDownloadService};
pub use error::ProviderError;
pub use http::TranslationHttpClient;
pub use local_llama::{LocalLlamaRuntime, LocalRuntimeStatus};
pub use router::{ModelTestResult, TranslationRequest, TranslationResult, TranslationRouter};
pub use update::{
    DownloadProgress, Release, UpdateCheckOutcome, UpdateDownloadError, VerifiedUpdate,
    check_latest_release, download_update,
};

use bs_platform::diagnostics::Trace;

/// Keep image paragraph inputs and the local prompt on the same opt-in path.
pub fn hymt_trial_enabled(model: &bs_core::ModelAsset) -> bool {
    model.id == bs_core::catalog::HY_MT
        && model.source == bs_core::ModelSource::LocalManaged
        && std::env::var_os("BABELSNAP_HYMT_TRIAL").as_deref() == Some("1".as_ref())
}

tokio::task_local! {
    static REQUEST_TRACE: Trace;
}

/// Scope timing to the polled future. Concurrent requests on the same thread
/// must never share a trace. Newly spawned tasks need an explicit scope.
pub async fn with_trace<T>(trace: Trace, work: impl Future<Output = T>) -> T {
    REQUEST_TRACE.scope(trace, work).await
}

/// Preserve the request when moving synchronous work to a blocking worker.
pub fn with_trace_sync<T>(trace: Trace, work: impl FnOnce() -> T) -> T {
    REQUEST_TRACE.sync_scope(trace, work)
}

/// A standalone router or benchmark starts its own operation.
pub fn current_trace() -> Trace {
    REQUEST_TRACE
        .try_with(|&trace| trace)
        .unwrap_or_else(|_| Trace::start())
}
