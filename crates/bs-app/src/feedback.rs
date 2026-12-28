use bs_core::CoreError;
use bs_docs::DocsError;
use bs_platform::PlatformError;
use bs_providers::{ModelDownloadError, ProviderError};
use bs_storage::StorageError;

use crate::{controller::AppError, view_model::tr};

pub(crate) fn notice(code: &str, english: bool) -> &'static str {
    let (zh, en) = match code {
        "format-arguments" => ("占位符有变化，请核对", "Check changed placeholders"),
        "selection-paused" => ("划词监听已暂停", "Selection monitoring paused"),
        "selection-shortcut-retained" => (
            "无法注册新快捷键，已保留原设置，请录制其他组合",
            "Could not register the new shortcut. The previous shortcut was kept. Record another combination.",
        ),
        "selection-recording" => ("按下快捷键，Esc 取消", "Press a shortcut, or Esc to cancel"),
        "selection-hotkey-failed" => (
            "无法注册划词快捷键，请录制其他组合",
            "Could not register the selection shortcut. Record another combination.",
        ),
        "selection-mac-access" => (
            "请在「系统设置 → 隐私与安全性」中允许 BabelSnap 使用辅助功能和输入监控",
            "Allow BabelSnap in Accessibility and Input Monitoring under System Settings → Privacy & Security",
        ),
        "selection-portal" => (
            "桌面全局快捷键 Portal 不可用",
            "Global Shortcuts portal unavailable",
        ),
        "selection-use-hotkey" => (
            "桌面无法监听选区，请使用「划选后按快捷键」",
            "Use Select then hotkey on this desktop",
        ),
        "selection-unsupported" => (
            "此平台尚未支持全局划词",
            "Global selection is unavailable on this platform",
        ),
        "selection-hooks-failed" => (
            "划词监听启动失败，请暂停后重试",
            "Could not start selection hooks. Pause and resume to retry.",
        ),
        "selection-hotkey" => ("划词快捷键已注册", "Selection shortcut registered"),
        "selection-keyboard" => ("正在监听双击 Ctrl+C", "Listening for double Ctrl+C"),
        "selection-both" => (
            "正在监听修饰键和鼠标划选",
            "Listening for modifier and mouse selection",
        ),
        "selection-mouse" => ("正在监听鼠标划选", "Listening for mouse selection"),
        "selection-apps-failed" => (
            "无法列出运行中的应用，可手动添加",
            "Cannot list running apps. Enter an app name manually.",
        ),
        "selection-target" => (
            "无法确认目标应用，请重新划选",
            "Could not verify the target app. Select the text again.",
        ),
        "selection-release" => (
            "请松开修饰键后重新划选",
            "Release the modifier and try selecting again.",
        ),
        "selection-empty" => (
            "未取得可翻译的选区，请重新划选",
            "No readable text was selected. Select the text again.",
        ),
        "selection-clipboard-too-large" => (
            bs_platform::SELECTION_CLIPBOARD_TOO_LARGE,
            "The clipboard contents are too large. Your clipboard was preserved.",
        ),
        "selection-clipboard" => (
            "无法安全取词，请手动复制后粘贴到窗口翻译",
            "Could not safely read the selection. Copy it manually and paste into Translate.",
        ),
        "selection-confirm" => (
            "请先在划词设置中重新确认翻译模型",
            "Confirm the model in selection settings first.",
        ),
        "selection-translation-failed" => (
            "翻译失败，请检查模型设置或重试",
            "Translation failed. Check the model or retry.",
        ),
        "selection-service-failed" => (
            "无法完成划词操作，请检查配置和历史记录",
            "Check selection settings and history storage, then retry.",
        ),
        "rapid-activated" => (
            "RapidOCR 已安装，可在各功能中选择",
            "RapidOCR installed. Choose it in each feature.",
        ),
        "model-saved" => ("模型配置已保存", "Model configuration saved"),
        "model-downloaded" => ("模型下载完成", "Model downloaded"),
        "download-cancelled" => ("已取消模型下载", "Model download cancelled"),
        "model-removed" => ("已移除模型", "Model removed"),
        "model-unloaded" => ("本地模型已卸载", "Local model unloaded"),
        "history-write" => (
            "译文已保留，历史写入失败。请检查磁盘空间和目录权限。",
            "Translation kept. Could not save history. Check disk space and permissions.",
        ),
        "history-busy" => (
            "历史任务繁忙，请稍后重试。",
            "History is busy. Try again shortly.",
        ),
        "history-cleared" => ("已清空历史", "History cleared"),
        "copied" => ("已复制", "Copied"),
        "clipboard" => (
            "剪贴板不可用。可选中文字后手动复制。",
            "Clipboard unavailable. Select the text to copy it manually.",
        ),
        "update-rollback" => (
            "便携版更新失败。请关闭占用安装文件的程序后重试，或手动下载安装包。",
            "The portable update failed. Close programs using the installation files and try again, or download the update manually.",
        ),
        "runtime-init" => (
            "无法启动工作台服务",
            "The workbench service could not start",
        ),
        "not-configurable" => (
            "该模型不支持手动配置",
            "This model does not support configuration",
        ),
        "vision-unavailable" => (
            "请在翻译截图设置中选择支持图片输入的本机专用模型，或切换到 OCR 翻译",
            "Choose a local image translation model in Capture settings or switch to OCR translation.",
        ),
        "vision-sample" => (
            "未正确读出样图文字，请确认模型与后端均支持图片输入",
            "Sample text did not match. Check image support in both model and server.",
        ),
        "vision-text" => (
            "当前使用视觉翻译。要翻译提取的文字，请在截图设置中切换到 OCR 翻译。",
            "Switch to OCR translation in Capture settings to translate extracted text.",
        ),
        "vision-encode" => (
            "无法编码选区，请缩小选区后重试",
            "Could not encode the selection. Try a smaller area.",
        ),
        "ocr-not-ready" => (
            "请先安装文件或完成配置，再选择此 OCR 服务",
            "Install the files or complete setup before selecting this OCR service",
        ),
        "credentials-required" => (
            "请为当前端点填写完整凭据",
            "Enter all credentials for the current endpoint",
        ),
        "model-name-required" => ("请填写远程模型名称", "Enter the remote model name"),
        "invalid-model-value" => ("模型名称或区域格式无效", "Invalid model name or region"),
        "settings-unavailable" => (
            "暂时无法确认服务配置，已暂停发送，正在重试",
            "Cannot verify service settings. Sending paused. Retrying…",
        ),
        "capture-changed" => ("配置已变更，请重新操作", "Settings changed. Try again."),
        "module-disabled" => ("请先在功能中心启用此功能", "Enable this in Features first"),
        "missing-path" => ("文件或目录已不存在", "The file or folder no longer exists"),
        "open-path" => (
            "无法通过系统打开路径",
            "The system could not open this path",
        ),
        "diagnostics-unavailable" => ("无法启动诊断日志", "Could not start diagnostics"),
        "diagnostics-export-failed" => (
            "无法导出日志，请另选文件名并检查文件夹权限和磁盘空间",
            "Could not export logs. Choose another name and check folder permissions and free space.",
        ),
        "diagnostics-cancelled" => ("已取消导出日志", "Log export cancelled"),
        "diagnostics-dialog" => (
            "无法打开日志保存窗口，请重试",
            "Could not open the Save As dialog. Try again.",
        ),
        "diagnostics-clear" => ("无法清空诊断日志", "Could not clear diagnostics"),
        "document-interrupted" => ("文档任务已中断", "The document job was interrupted"),
        "fetch-unavailable" => (
            "该服务不支持拉取模型",
            "This provider cannot list its models",
        ),
        "lookup-failed" => (
            "拉取模型失败，请检查地址、凭据及服务状态",
            "Could not list models. Check the endpoint, credentials, and server.",
        ),
        "download-unavailable" => (
            "该模型没有可用的下载源",
            "No download source is available for this model",
        ),
        "download-busy" => (
            "已有下载任务正在运行",
            "A model download is already in progress",
        ),
        "download-network" => (
            "下载连接失败，可重试续传或切换镜像",
            "Download failed. Retry to resume or switch mirrors.",
        ),
        "download-too-large" => (
            "下载体积超出模型文件上限",
            "The download exceeds the model file size limit",
        ),
        "download-checksum" => (
            "文件校验失败，请重新下载",
            "Checksum verification failed. Download the file again.",
        ),
        "download-existing" => (
            "已有同名文件，但校验未通过",
            "A file with this name exists and failed verification",
        ),
        "invalid-gguf" => (
            "请选择一个存在的 GGUF 文件并输入绝对路径",
            "Enter the absolute path to an existing GGUF file",
        ),
        "invalid-onnx" => (
            "请选择有效的 ONNX 模型文件",
            "Choose a valid ONNX model file",
        ),
        "model-file-in-use" => ("请先卸载正在运行的模型", "Unload the running model first"),
        _ => ("操作失败，请重试", "The action failed. Try again."),
    };
    tr(english, zh, en)
}

pub(crate) fn capture_shortcut_error(
    shortcut: &str,
    error: &PlatformError,
    english: bool,
) -> String {
    match (english, error) {
        (false, PlatformError::HotkeyConflict) => {
            format!("快捷键 {shortcut} 已被其他程序占用或被系统保留，请录制其他组合")
        }
        (true, PlatformError::HotkeyConflict) => format!(
            "Shortcut {shortcut} is in use by another app or reserved by the system. Record another shortcut."
        ),
        (false, _) => format!("快捷键 {shortcut} 注册失败：{error}"),
        (true, _) => format!("Could not register shortcut {shortcut}."),
    }
}

pub(crate) fn selection_shortcut_conflict(shortcut: &str, retained: bool, english: bool) -> String {
    match (english, retained) {
        (false, false) => format!("划词快捷键 {shortcut} 已被占用，请录制新快捷键"),
        (false, true) => format!("快捷键 {shortcut} 已被占用，已保留原设置，请录制其他组合"),
        (true, false) => {
            format!("Selection shortcut {shortcut} is already in use. Record a new shortcut.")
        }
        (true, true) => format!(
            "Shortcut {shortcut} is already in use. The previous shortcut was kept. Record another combination."
        ),
    }
}

pub(crate) fn error(error: &AppError, english: bool) -> String {
    if let AppError::Docs(error) = error {
        return docs_error(error, english);
    }
    if let AppError::Message(code) = error {
        return notice(code, english).into();
    }
    if !english {
        return error.to_string();
    }
    if let AppError::ExportHistoryLink(path, _) = error {
        return format!(
            "Saved to {}. The history link could not be updated.",
            path.display()
        );
    }
    match error {
        AppError::Core(error) => core(error),
        AppError::Storage(StorageError::Domain(error)) => core(error),
        AppError::Storage(StorageError::TranslationModelUnconfirmed(_))
        | AppError::Provider(ProviderError::ConfirmationRequired(_)) => {
            "Confirm this module's translation model first."
        }
        AppError::Storage(StorageError::SecretsDecryptFailed) => {
            "Saved credentials could not be decrypted."
        }
        AppError::Storage(StorageError::InvalidCredential) => {
            "Invalid credentials, or credentials appear in the model configuration."
        }
        AppError::Storage(StorageError::Platform(_)) => {
            "The system credential store is unavailable."
        }
        AppError::Storage(StorageError::Sqlite(_)) => {
            "The history database could not complete the operation."
        }
        AppError::Storage(StorageError::Io(_)) => "The file operation failed.",
        AppError::AutoStart(bs_platform::PlatformError::AutoStartRollbackFailed) => {
            "Saving settings failed, and the previous system startup entry could not be restored."
        }
        AppError::AutoStart(_) => "The system startup entry could not be updated.",
        AppError::Provider(ProviderError::Core(error)) => core(error),
        AppError::Download(error) => match error {
            ModelDownloadError::Core(error) => core(error),
            ModelDownloadError::Unavailable => notice("download-unavailable", true),
            ModelDownloadError::Busy => notice("download-busy", true),
            ModelDownloadError::Network => notice("download-network", true),
            ModelDownloadError::TooLarge => notice("download-too-large", true),
            ModelDownloadError::Checksum => notice("download-checksum", true),
            ModelDownloadError::Existing => notice("download-existing", true),
            ModelDownloadError::Cancelled => notice("download-cancelled", true),
            ModelDownloadError::InvalidGguf => notice("invalid-gguf", true),
            ModelDownloadError::InvalidOnnx => notice("invalid-onnx", true),
            ModelDownloadError::InvalidRapidImport => "Choose a folder containing the selected RapidOCR model files or enter the path to one of them.",
            ModelDownloadError::RapidImportChecksum(file) => return format!("{file} failed verification. Select the matching RapidAI v3.10.0 file."),
            ModelDownloadError::File => {
                "Could not access model files. Check permissions and free space."
            }
            ModelDownloadError::Settings(_) => {
                "Could not save the model pool. Check settings directory permissions."
            }
        },
        AppError::Provider(ProviderError::Unauthorized(_)) => {
            "Authentication failed. Check the credentials and service permissions."
        }
        AppError::Provider(ProviderError::RateLimited(_)) => {
            "The service is rate limiting requests. Try again later."
        }
        AppError::Provider(ProviderError::PayloadTooLarge(_)) => {
            "The input is too long. Try translating less text."
        }
        AppError::Provider(ProviderError::Timeout(_)) => "The provider timed out. Try again.",
        AppError::Provider(ProviderError::Network(_)) => {
            "Could not connect. Check the network and endpoint."
        }
        AppError::Provider(ProviderError::NotInstalled(_)) => {
            "Install the model and local runtime first."
        }
        AppError::Provider(ProviderError::Validation(_)) => {
            "Check the input, languages, and model configuration."
        }
        AppError::Provider(ProviderError::Upstream(404, _)) => {
            "The service could not find the endpoint or model."
        }
        AppError::Provider(_) => "The provider could not complete the request.",
        _ => "The action failed. Try again.",
    }
    .into()
}

pub(crate) fn docs_error(error: &DocsError, english: bool) -> String {
    if !english {
        return error.to_string();
    }
    match error {
        DocsError::Cancelled => "Cancelled",
        DocsError::NoImageText => "No text was recognized in the image.",
        DocsError::Image(_) => "Check the image format and dimensions.",
        DocsError::DocumentFormat => "Choose a DOCX, PPTX, XLSX, or PDF file.",
        DocsError::DocumentSize => "Choose a nonempty document up to 50 MiB.",
        DocsError::QueueFull => "Three document jobs are already active. Wait or cancel a job.",
        DocsError::InvalidOffice => "The Office document is invalid, protected, or damaged.",
        DocsError::OfficeBudget => {
            "The Office archive exceeds the entry or decompressed size limit."
        }
        DocsError::NoDocumentText => "The document contains no translatable text.",
        DocsError::PdfRuntimeMissing => "Unpack the BabelSnap offline PDF runtime into runtime/pdf in the app data folder, then submit the document again.",
        DocsError::PdfExtract => {
            "Could not extract this PDF. Check its format, encryption, and integrity."
        }
        DocsError::PdfRefill => "Could not write the translated PDF. Check the file and runtime.",
        DocsError::PdfBudget => {
            "The PDF exceeds the extraction limits. Split it or reduce the image resolution."
        }
        DocsError::PdfTimeout => "PDF processing timed out. Retry or split the document.",
        DocsError::Io(_) => {
            "Could not access the file. Check the path, permissions, and free space."
        }
        DocsError::Join(_) => "Background processing stopped. Try again.",
        DocsError::Core(error)
        | DocsError::Storage(StorageError::Domain(error))
        | DocsError::Provider(ProviderError::Core(error)) => core(error),
        DocsError::Storage(StorageError::TranslationModelUnconfirmed(_))
        | DocsError::Provider(ProviderError::ConfirmationRequired(_)) => {
            "Confirm this module's translation model first."
        }
        DocsError::Storage(_) => "Could not access local settings or save the result.",
        DocsError::Provider(_) => {
            "The translation or OCR provider failed. Check its configuration and connection."
        }
    }
    .into()
}

fn core(error: &CoreError) -> &'static str {
    match error {
        CoreError::InvalidImageSize => "The image is empty or exceeds the OCR size limits.",
        CoreError::InvalidImageFormat => "Use a valid PNG, JPEG, WebP, or BMP image.",
        CoreError::UnknownModel => "The model no longer exists.",
        CoreError::InvalidModelId => "The model changed. Refresh and try again.",
        CoreError::BuiltInModel => "Built-in models cannot be replaced or removed.",
        CoreError::InvalidBinding => "Invalid language or model binding.",
        CoreError::UnknownProvider => "Unsupported provider type.",
        CoreError::InvalidResultsDirectory => "Enter an absolute path to the results folder.",
        CoreError::InvalidUnloadTimeout => "Invalid idle unload timeout.",
        CoreError::InvalidEndpoint => {
            "Enter a valid service endpoint. HTTP is allowed only on loopback."
        }
        CoreError::ChunkBudgetTooSmall => "The provider cannot handle this text segment.",
        CoreError::InvalidHotkey => "Enter a nonempty keyboard shortcut.",
    }
}
