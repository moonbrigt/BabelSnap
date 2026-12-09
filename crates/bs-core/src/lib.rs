pub mod capture;
pub mod catalog;
pub mod chunking;
pub mod cli;
pub mod history;
pub mod labs;
pub mod models;
pub mod ocr;
pub mod registry;
pub mod selection;
pub mod settings;
pub mod update;
pub mod validation;
pub mod version;

pub use capture::*;
pub use catalog::ModelPoolCatalog;
pub use chunking::*;
pub use cli::{CliOptions, StartupOptions, parse_cli_args};
pub use history::*;
pub use labs::*;
pub use models::*;
pub use ocr::*;
pub use registry::*;
use serde::{Deserialize, Serialize};
pub use settings::*;
use thiserror::Error;
pub use validation::*;
pub use version::*;

pub const APP_NAME: &str = "BabelSnap";
pub const APP_SHORT_NAME: &str = "BS";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelKind {
    Translation,
    Ocr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelSource {
    Free,
    LocalManaged,
    LocalExternal,
    Cloud,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModuleId {
    Capture,
    SilentOcr,
    IoTranslate,
    SelectionTranslate,
    History,
    Developer,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiLanguage {
    #[default]
    ZhHans,
    En,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("快捷键不能为空")]
    InvalidHotkey,
    #[error("图片为空、超过 20 MiB 或超出识别尺寸限制")]
    InvalidImageSize,
    #[error("图片格式无效，请使用 PNG、JPEG、WebP 或 BMP")]
    InvalidImageFormat,
    #[error("模型不存在")]
    UnknownModel,
    #[error("模型编号无效或重复")]
    InvalidModelId,
    #[error("不能替换或移除内置模型")]
    BuiltInModel,
    #[error("模块绑定无效")]
    InvalidBinding,
    #[error("不支持的服务商类型")]
    UnknownProvider,
    #[error("结果目录必须是绝对路径")]
    InvalidResultsDirectory,
    #[error("本地模型空闲卸载时间无效")]
    InvalidUnloadTimeout,
    #[error("服务地址无效")]
    InvalidEndpoint,
    #[error("分片预算无法容纳字符或换行符")]
    ChunkBudgetTooSmall,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;

    fn assert_round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: T,
        name: &str,
    ) {
        let encoded = serde_json::to_string(&value).unwrap();
        assert_eq!(encoded, format!("\"{name}\""));
        assert_eq!(serde_json::from_str::<T>(&encoded).unwrap(), value);
    }

    #[test]
    fn enums_have_stable_wire_names() {
        assert_round_trip(ModelKind::Translation, "translation");
        assert_round_trip(ModelKind::Ocr, "ocr");
        assert_round_trip(ModelSource::Free, "free");
        assert_round_trip(ModelSource::LocalManaged, "local-managed");
        assert_round_trip(ModelSource::LocalExternal, "local-external");
        assert_round_trip(ModelSource::Cloud, "cloud");
        assert_round_trip(ModuleId::Capture, "capture");
        assert_round_trip(ModuleId::IoTranslate, "io-translate");
        assert_round_trip(ModuleId::SelectionTranslate, "selection-translate");
        assert_round_trip(ModuleId::History, "history");
        assert_round_trip(ModuleId::Developer, "developer");
        assert_round_trip(UiLanguage::ZhHans, "zh-hans");
        assert_round_trip(UiLanguage::En, "en");
    }
}
