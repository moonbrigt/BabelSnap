use thiserror::Error;
#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("无效的 RGBA 尺寸、像素或标注参数")]
    InvalidInput,
    #[error(transparent)]
    Scroll(#[from] bs_core::ScrollError),
    #[error(transparent)]
    Platform(#[from] bs_platform::PlatformError),
    #[error(transparent)]
    Png(#[from] png::EncodingError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("截图后台任务中断")]
    WorkerStopped,
}
pub(crate) fn stride(width: u32) -> Result<usize, CaptureError> {
    if width == 0 {
        return Err(CaptureError::InvalidInput);
    }
    (width as usize)
        .checked_mul(4)
        .ok_or(CaptureError::InvalidInput)
}
