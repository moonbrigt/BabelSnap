mod adapters;
pub mod discovery;
pub mod downloads;
pub mod error;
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
