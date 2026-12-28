use bs_core::{CoreError, ModuleId};
use bs_storage::StorageError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("{0}")]
    Validation(String),
    #[error("请先重新确认此模块的翻译模型")]
    ConfirmationRequired(ModuleId),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    RateLimited(String),
    #[error("{0}")]
    PayloadTooLarge(String),
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    Network(String),
    #[error("{1}")]
    Upstream(u16, String),
    #[error("{0}")]
    NotInstalled(String),
    #[error("{0}")]
    Storage(StorageError),
    #[error("{0}")]
    Core(#[from] CoreError),
}

impl From<StorageError> for ProviderError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::TranslationModelUnconfirmed(module) => Self::ConfirmationRequired(module),
            other => Self::Storage(other),
        }
    }
}

impl ProviderError {
    pub fn diagnostic_code(&self) -> bs_platform::diagnostics::ErrorCode {
        use bs_platform::diagnostics::ErrorCode;
        match self {
            Self::Validation(_) => ErrorCode::Validation,
            Self::ConfirmationRequired(_) => ErrorCode::ConfirmationRequired,
            Self::Unauthorized(_) => ErrorCode::Unauthorized,
            Self::RateLimited(_) => ErrorCode::RateLimited,
            Self::PayloadTooLarge(_) => ErrorCode::PayloadTooLarge,
            Self::Timeout(_) => ErrorCode::Timeout,
            Self::Network(_) => ErrorCode::Network,
            Self::Upstream(..) => ErrorCode::Upstream,
            Self::NotInstalled(_) => ErrorCode::NotInstalled,
            Self::Storage(error) => error.diagnostic().0,
            Self::Core(CoreError::InvalidBinding) => ErrorCode::InvalidBinding,
            Self::Core(CoreError::InvalidEndpoint) => ErrorCode::InvalidEndpoint,
            Self::Core(CoreError::InvalidImageSize) => ErrorCode::PayloadTooLarge,
            Self::Core(CoreError::InvalidImageFormat | CoreError::ChunkBudgetTooSmall) => {
                ErrorCode::Validation
            }
            Self::Core(_) => ErrorCode::Config,
        }
    }

    pub(crate) fn status(status: u16) -> Self {
        match status {
            400 | 422 => Self::Validation("服务拒绝了请求，请检查语言和模型配置".into()),
            401 | 403 => Self::Unauthorized("服务认证失败，请检查凭据和服务权限".into()),
            404 => Self::Upstream(404, "找不到端点或模型，请检查服务地址和模型名称".into()),
            408 | 504 => Self::Timeout("服务请求超时，请稍后重试".into()),
            413 | 414 => Self::PayloadTooLarge("内容过长，请缩短文本后重试".into()),
            429 => Self::RateLimited("服务限流，请稍后重试或切换服务".into()),
            500..=599 => Self::Upstream(status, "服务暂时不可用，请稍后重试".into()),
            _ => Self::Upstream(status, format!("服务返回 HTTP {status}")),
        }
    }

    pub(crate) fn http(error: reqwest::Error) -> Self {
        use bs_platform::diagnostics::{Detail, ErrorCode, Stage};
        let stage = if error.is_builder() {
            Stage::NetworkBuild
        } else if error.is_connect() {
            Stage::NetworkConnect
        } else if error.is_body() {
            Stage::NetworkBody
        } else {
            Stage::NetworkRequest
        };
        let code = if error.is_timeout() {
            ErrorCode::Timeout
        } else if error.is_builder() {
            ErrorCode::Validation
        } else {
            ErrorCode::Network
        };
        let mut cause = std::error::Error::source(&error);
        let mut detail = Detail::None;
        while let Some(source) = cause {
            if let Some(io) = source.downcast_ref::<std::io::Error>()
                && io.raw_os_error().is_some()
            {
                detail = Detail::io(io);
                break;
            }
            cause = source.source();
        }
        crate::current_trace().report(stage, code, detail);
        if error.is_timeout() {
            Self::status(504)
        } else if error.is_builder() {
            Self::Validation("请求配置无效，请检查服务地址和凭据".into())
        } else {
            Self::Network("网络无法连接服务，请检查网络或代理设置".into())
        }
    }

    pub(crate) fn malformed() -> Self {
        use bs_platform::diagnostics::{ErrorCode, Stage};
        crate::current_trace().outcome(Stage::NetworkDecode, ErrorCode::InvalidResponse);
        Self::Upstream(502, "服务返回格式异常，请稍后重试".into())
    }

    pub(crate) fn invalid_output() -> Self {
        use bs_platform::diagnostics::{ErrorCode, Stage};
        crate::current_trace().outcome(Stage::ProviderOutput, ErrorCode::InvalidOutput);
        Self::Upstream(502, "翻译服务返回内容无效，请稍后重试".into())
    }
}
