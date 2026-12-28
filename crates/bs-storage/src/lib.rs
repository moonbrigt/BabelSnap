pub mod export;
pub mod history_store;
pub mod paths;
mod rapid_files;
pub use rapid_files::{RapidOcrFiles, rapid_file_present};
pub mod secret_store;
pub mod settings_store;

pub use export::{MarkdownExport, ResultExportService, sanitize_result_stem};
pub use history_store::SqliteHistoryStore;
pub use paths::AppDataPaths;
pub use secret_store::{ResolvedSecrets, SecretStore};
pub use settings_store::{JsonSettingsStore, atomic_write, backup_corrupt_file};

use bs_core::{CoreError, ModuleId};
use bs_platform::PlatformError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("--isolated requires --data-root <path>")]
    MissingIsolatedDataRoot,
    #[error("--data-root requires a non-empty path")]
    EmptyDataRoot,
    #[error("could not resolve the data directory: {0}")]
    ResolveDataRoot(#[source] std::io::Error),
    #[error("the OS did not provide a user data directory")]
    NoUserDirectories,
    #[error("文件操作失败")]
    Io(#[from] std::io::Error),
    #[error("JSON 设置无效")]
    Json(#[from] serde_json::Error),
    #[error("SQLite 历史库操作失败")]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Domain(#[from] CoreError),
    #[error(transparent)]
    Platform(#[from] PlatformError),
    #[error("设置或凭据存储锁不可用")]
    LockPoisoned,
    #[error("模块 {0:?} 的翻译模型待确认")]
    TranslationModelUnconfirmed(ModuleId),
    #[error("无法解密已保存的服务凭据")]
    SecretsDecryptFailed,
    #[error("凭据格式无效，或凭据出现在模型配置中")]
    InvalidCredential,
    #[error("模型配置保存失败，且未能恢复原有凭据")]
    SecretsRollbackFailed(#[source] std::io::Error),
    #[error("导出文件名或目录无效")]
    InvalidExportPath,
    #[error("导出时间无效")]
    InvalidExportTimestamp,
}

use bs_platform::diagnostics::{Detail, ErrorCode};

impl StorageError {
    /// Never forward a SQLite message, JSON input, path or vault error string.
    pub fn diagnostic(&self) -> (ErrorCode, Detail) {
        let code = match self {
            Self::Io(e) | Self::ResolveDataRoot(e) | Self::SecretsRollbackFailed(e) => {
                return (ErrorCode::io(e), Detail::io(e));
            }
            Self::Sqlite(e) => {
                return (
                    ErrorCode::Sqlite,
                    e.sqlite_error()
                        .map_or(Detail::None, |e| Detail::Sqlite(e.extended_code)),
                );
            }
            Self::Json(_) => ErrorCode::Json,
            Self::TranslationModelUnconfirmed(_) => ErrorCode::ConfirmationRequired,
            Self::InvalidCredential
            | Self::SecretsDecryptFailed
            | Self::Platform(PlatformError::SecretProtectionFailed) => ErrorCode::CredentialStore,
            Self::Domain(_) => ErrorCode::Config,
            _ => ErrorCode::Storage,
        };
        (code, Detail::None)
    }
}
