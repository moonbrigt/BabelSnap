use std::future::Future;

use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum DocsError {
    #[error("操作已取消")]
    Cancelled,
    #[error("图片中没有识别到文字")]
    NoImageText,
    #[error("无法读取或生成图片，请检查图片格式和尺寸")]
    Image(#[from] image::ImageError),
    #[error("请选择 .docx、.pptx、.xlsx 或 .pdf 文件")]
    DocumentFormat,
    #[error("请选择非空文档，大小不得超过 50 MiB")]
    DocumentSize,
    #[error("已有三个文档任务，请等待或取消其中一个")]
    QueueFull,
    #[error("Office 文档结构无效、受保护或已损坏")]
    InvalidOffice,
    #[error("Office 压缩包超出条目数或解压大小上限")]
    OfficeBudget,
    #[error("文档中没有可翻译的文字")]
    NoDocumentText,
    #[error(
        "缺少 PDF 运行时。请将 BabelSnap 离线 PDF 运行时解压到应用数据目录下的 runtime/pdf，再重新提交。"
    )]
    PdfRuntimeMissing,
    #[error("无法提取 PDF，请检查文件格式、加密状态及文件是否损坏")]
    PdfExtract,
    #[error("无法生成译文 PDF，请检查文件和 PDF 运行时")]
    PdfRefill,
    #[error("PDF 提取内容超出大小或像素上限，请拆分文档或降低图像分辨率")]
    PdfBudget,
    #[error("PDF 处理超时，请重试或拆分文档")]
    PdfTimeout,
    #[error("无法访问文档或图片，请检查路径、文件权限和可用磁盘空间")]
    Io(#[from] std::io::Error),
    #[error("无法完成后台文件或图片处理")]
    Join(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Core(#[from] bs_core::CoreError),
    #[error(transparent)]
    Storage(#[from] bs_storage::StorageError),
    #[error(transparent)]
    Provider(#[from] bs_providers::ProviderError),
}

use bs_platform::diagnostics::{Detail, ErrorCode, Stage, Trace};

impl DocsError {
    pub fn diagnose(&self, trace: Trace, stage: Stage) {
        let code = match self {
            Self::Cancelled => ErrorCode::Cancelled,
            Self::NoDocumentText | Self::NoImageText => ErrorCode::Empty,
            Self::Image(_) => ErrorCode::InvalidImage,
            Self::DocumentFormat => ErrorCode::Validation,
            Self::DocumentSize | Self::OfficeBudget => ErrorCode::PayloadTooLarge,
            Self::QueueFull => ErrorCode::Busy,
            Self::InvalidOffice => ErrorCode::InvalidOffice,
            Self::PdfRuntimeMissing => ErrorCode::NotInstalled,
            Self::PdfExtract => ErrorCode::PdfExtract,
            Self::PdfRefill => ErrorCode::PdfRefill,
            Self::PdfBudget => ErrorCode::PdfBudget,
            Self::PdfTimeout => ErrorCode::Timeout,
            Self::Join(_) => ErrorCode::Worker,
            Self::Core(_) => ErrorCode::Config,
            Self::Io(error) => return trace.io(stage, error),
            Self::Storage(error) => {
                let (code, detail) = error.diagnostic();
                return trace.report(stage, code, detail);
            }
            Self::Provider(error) => error.diagnostic_code(),
        };
        trace.report(stage, code, Detail::None);
    }
}

pub(crate) fn check_cancel(stop: &CancellationToken) -> Result<(), DocsError> {
    if stop.is_cancelled() {
        return Err(DocsError::Cancelled);
    }
    Ok(())
}

pub(crate) async fn cancellable<T, E: Into<DocsError>>(
    stop: &CancellationToken,
    future: impl Future<Output = Result<T, E>>,
) -> Result<T, DocsError> {
    tokio::select! {
        biased;
        () = stop.cancelled() => Err(DocsError::Cancelled),
        result = future => result.map_err(Into::into),
    }
}
