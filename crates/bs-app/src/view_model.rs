use bs_core::{
    FeatureCategory, GeneralSettings, HistoryEntry, HistoryRetention, HistorySourceKind,
    LabsCatalog, ModelAsset, ModelInstallState, ModelKind, ModelSource, ModuleId, ProviderRegistry,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::{
    ActiveBindingInfo, GeneralState, HistoryDetail, HistoryRowItem, LabCardItem, ModelGroup,
    ModelRowItem, PoolKind, UiPage, controller::AppSnapshot, labels,
};

pub(crate) use bs_core::registry::TRANSLATION_LANGUAGES as LANGUAGE_CODES;

const RETENTION: [HistoryRetention; 5] = [
    HistoryRetention::Off,
    HistoryRetention::Hours24,
    HistoryRetention::Days7,
    HistoryRetention::Days30,
    HistoryRetention::Forever,
];
pub(crate) fn list<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items.into_iter().collect::<Vec<_>>()))
}

pub(crate) fn tr<'a>(english: bool, zh: &'a str, en: &'a str) -> &'a str {
    if english { en } else { zh }
}

pub(crate) fn page(module: ModuleId) -> UiPage {
    match module {
        ModuleId::Capture => UiPage::Capture,
        ModuleId::SilentOcr => UiPage::SilentOcr,
        ModuleId::IoTranslate => UiPage::Io,
        ModuleId::SelectionTranslate => UiPage::Selection,
        ModuleId::History => UiPage::History,
        ModuleId::Developer => UiPage::Developer,
    }
}

pub(crate) fn module(page: UiPage) -> Option<ModuleId> {
    match page {
        UiPage::Capture => Some(ModuleId::Capture),
        UiPage::SilentOcr => Some(ModuleId::SilentOcr),
        UiPage::Io => Some(ModuleId::IoTranslate),
        UiPage::Selection => Some(ModuleId::SelectionTranslate),
        UiPage::History => Some(ModuleId::History),
        UiPage::Developer => Some(ModuleId::Developer),
        UiPage::Labs | UiPage::General => None,
    }
}

pub(crate) fn module_title(module: ModuleId, english: bool) -> &'static str {
    LabsCatalog::all()
        .iter()
        .find(|feature| feature.id == module)
        .map_or("", |feature| {
            tr(english, feature.title_zh, feature.title_en)
        })
}

pub(crate) fn kind(kind: PoolKind) -> ModelKind {
    match kind {
        PoolKind::Translation => ModelKind::Translation,
        PoolKind::Ocr => ModelKind::Ocr,
    }
}

pub(crate) fn valid_languages(source: i32, target: i32) -> bool {
    (0..LANGUAGE_CODES.len() as i32).contains(&source)
        && (0..LANGUAGE_CODES.len() as i32 - 1).contains(&target)
}

pub(crate) fn language(index: i32) -> &'static str {
    LANGUAGE_CODES
        .get(index as usize)
        .copied()
        .unwrap_or("auto")
}

pub(crate) fn source_index(language: &str) -> i32 {
    let normalized = language.to_ascii_lowercase();
    let code = match normalized.as_str() {
        "zh" | "zh-cn" | "zh-sg" | "zh-hans" => "zh-Hans",
        "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant" => "zh-Hant",
        other => other.split('-').next().unwrap_or_default(),
    };
    LANGUAGE_CODES
        .iter()
        .position(|candidate| *candidate == code)
        .unwrap_or(0) as i32
}

pub(crate) fn target_index(language: &str) -> i32 {
    source_index(language).saturating_sub(1).max(0)
}

pub(crate) fn retention(index: i32) -> HistoryRetention {
    RETENTION.get(index as usize).copied().unwrap_or_default()
}

pub(crate) fn general(settings: &GeneralSettings) -> GeneralState {
    GeneralState {
        start_on_login: settings.start_on_login,
        close_to_tray: settings.close_to_tray,
        auto_check_updates: settings.auto_check_updates,
        hide_on_capture: settings.hide_main_window_on_capture,
        results_directory: settings.results_directory.to_string_lossy().as_ref().into(),
        retention: RETENTION
            .iter()
            .position(|value| *value == settings.history_retention)
            .unwrap_or_default() as i32,
    }
}

pub(crate) fn lab_categories(english: bool) -> ModelRc<SharedString> {
    list(
        std::iter::once(tr(english, "全部", "All").into()).chain(FeatureCategory::ALL.map(
            |category| {
                let (zh, en) = category.names();
                tr(english, zh, en).into()
            },
        )),
    )
}

pub(crate) fn labs(
    snapshot: &AppSnapshot,
    english: bool,
    search: &str,
    category: i32,
) -> (ModelRc<LabCardItem>, ModelRc<LabCardItem>) {
    let mut navigation = Vec::new();
    let mut matches = Vec::new();
    let search = search.trim().to_lowercase();
    for feature in LabsCatalog::all() {
        let (category_zh, category_en) = feature.category.names();
        let item = LabCardItem {
            page: page(feature.id),
            has_settings: feature.has_settings(),
            title: tr(english, feature.title_zh, feature.title_en).into(),
            description: tr(english, feature.description_zh, feature.description_en).into(),
            category: tr(english, category_zh, category_en).into(),
            enabled: snapshot.labs.is_enabled(feature.id),
        };
        if item.enabled && feature.shows_in_sidebar() {
            navigation.push(item.clone());
        }
        if (category == 0
            || category > 0
                && FeatureCategory::ALL.get((category - 1) as usize) == Some(&feature.category))
            && [
                feature.title_zh,
                feature.title_en,
                feature.description_zh,
                feature.description_en,
                category_zh,
                category_en,
            ]
            .iter()
            .any(|text| text.to_lowercase().contains(&search))
        {
            matches.push(item);
        }
    }

    (list(navigation), list(matches))
}

pub(crate) fn binding(
    snapshot: &AppSnapshot,
    module: Option<ModuleId>,
    english: bool,
) -> ActiveBindingInfo {
    let Some(module) = module else {
        return ActiveBindingInfo::default();
    };
    let Some(binding) = snapshot.pool.bindings().get(&module) else {
        return ActiveBindingInfo::default();
    };
    let unconfirmed = snapshot.unconfirmed_translation_modules.contains(&module);
    let vision = !unconfirmed && binding.capture_mode == bs_core::CaptureTranslationMode::Vision;
    let model = if vision {
        snapshot.pool.capture_vision_model()
    } else {
        snapshot
            .pool
            .resolve_module_translation(module)
            .map(|b| b.asset)
    };
    ActiveBindingInfo {
        vision,
        language_note: language_note(
            model.map(|a| a.provider_key.as_str()),
            &binding.source_language,
            &binding.target_language,
            english,
        ),
        scope: model
            .map_or_else(
                || {
                    if vision {
                        tr(
                            english,
                            "请先选择支持图片输入的专用模型",
                            "Choose a local image translation model",
                        )
                    } else {
                        ""
                    }
                },
                |a| scope(a, english),
            )
            .into(),
        ocr_scope: ocr_scope(snapshot, module, english).into(),
        translation: model.map_or_else(SharedString::default, |asset| {
            labels::model_name(asset, english).into()
        }),
        ocr: ocr_binding_label(snapshot, module, english),
        source_index: source_index(&binding.source_language),
        target_index: target_index(&binding.target_language),
        unconfirmed: snapshot.unconfirmed_translation_modules.contains(&module),
    }
}

pub(crate) fn language_note(
    provider: Option<&str>,
    source: &str,
    target: &str,
    english: bool,
) -> SharedString {
    use bs_core::registry::LanguageLimit;
    match provider.and_then(|p| ProviderRegistry::language_limit(p, source, target)) {
        Some(LanguageLimit::SharedChineseCode) => tr(
            english,
            "此服务的简繁请求码相同，字形未验证",
            "Shared Chinese code. Output script unverified.",
        ),
        Some(LanguageLimit::AssumesChinese) => tr(
            english,
            "此方向的自动识别按中文原文处理",
            "Auto assumes Chinese input for this target.",
        ),
        Some(LanguageLimit::SimplifiedOnly) => tr(
            english,
            "此服务只支持译到简体中文",
            "Only Simplified Chinese output is supported.",
        ),
        Some(LanguageLimit::UnsupportedPair) => tr(
            english,
            "不支持此语言组合，请更换语言或模型",
            "Unsupported pair. Change languages or model.",
        ),
        None => "",
    }
    .into()
}

fn scope(asset: &ModelAsset, english: bool) -> &'static str {
    if is_local_endpoint(asset) {
        return tr(english, "本机服务", "Local server");
    }
    match asset.source {
        ModelSource::LocalManaged => tr(english, "本机", "On device"),
        ModelSource::LocalExternal if asset.id == bs_core::catalog::WINDOWS_NATIVE_OCR => {
            tr(english, "本机", "On device")
        }
        ModelSource::LocalExternal => tr(english, "本机服务", "Local server"),
        ModelSource::Free | ModelSource::Cloud => tr(english, "在线", "Online"),
    }
}

pub(crate) fn ocr_scope(snapshot: &AppSnapshot, module: ModuleId, english: bool) -> &'static str {
    if snapshot.pool.unconfirmed_ocr_modules().contains(&module) {
        return tr(english, "待确认", "Needs confirmation");
    }
    snapshot
        .ocr_engine(module)
        .map_or("", |ocr| match ocr.fallback {
            Some((id, _)) => snapshot
                .pool
                .asset(id)
                .map_or(tr(english, "未知", "Unknown"), |a| scope(a, english)),
            None => scope(ocr.binding.asset, english),
        })
}

pub(crate) fn ocr_binding_label(
    snapshot: &AppSnapshot,
    module: ModuleId,
    english: bool,
) -> SharedString {
    if snapshot.pool.unconfirmed_ocr_modules().contains(&module) {
        return tr(english, "待确认", "Needs confirmation").into();
    }
    snapshot
        .ocr_engine(module)
        .map_or_else(SharedString::default, |ocr| {
            let name = ocr.fallback.map_or_else(
                || labels::model_name(ocr.binding.asset, english),
                |(id, fallback)| {
                    snapshot
                        .pool
                        .asset(id)
                        .map_or(fallback, |asset| labels::model_name(asset, english))
                },
            );
            let label: SharedString = name.into();
            if module == ModuleId::SilentOcr {
                format!("{} · {label}", ocr_scope(snapshot, module, english)).into()
            } else {
                label
            }
        })
}

fn vision_note(
    issue: Option<bs_core::VisionIssue>,
    ready: bool,
    managed: bool,
    verified: bool,
    english: bool,
) -> &'static str {
    use bs_core::VisionIssue::*;
    match issue {
        Some(OcrOnly) => tr(
            english,
            "只识别文字，不能直接翻译图片",
            "OCR only. Cannot translate an image directly.",
        ),
        Some(TextOnly) => tr(
            english,
            "仅支持文字，请切换到 OCR 翻译",
            "Text only. Switch to OCR translation.",
        ),
        Some(Undeclared) => tr(
            english,
            "尚未声明图片输入能力，请在配置中确认",
            "Image support unknown. Confirm it in Settings.",
        ),
        Some(UnsupportedBackend) => tr(
            english,
            "当前接口未接入图片翻译",
            "This backend has no image translation adapter.",
        ),
        Some(RemoteEndpoint) => tr(
            english,
            "视觉翻译仅接入本机服务",
            "Vision translation requires a local endpoint.",
        ),
        None if !ready && managed => tr(
            english,
            "需同时安装模型和视觉投影文件",
            "Requires both the model and its vision projector.",
        ),
        None if !ready => tr(
            english,
            "请先完成模型配置",
            "Finish setting up this model first.",
        ),
        None if verified => tr(
            english,
            "本次启动已读对样图文字 · 仅输出文字",
            "Sample text matched this session · text output only",
        ),
        None => tr(
            english,
            "已声明图片输入，尚未验证 · 仅输出文字",
            "Image input declared, unverified · text output only",
        ),
    }
}

pub(crate) fn pool_groups(
    snapshot: &AppSnapshot,
    selected_kind: ModelKind,
    module: Option<ModuleId>,
    english: bool,
) -> ModelRc<ModelGroup> {
    let binding = module.and_then(|id| snapshot.pool.bindings().get(&id));
    let vision = module == Some(ModuleId::Capture)
        && selected_kind == ModelKind::Translation
        && binding.is_some_and(|b| b.capture_mode == bs_core::CaptureTranslationMode::Vision)
        && !snapshot
            .unconfirmed_translation_modules
            .contains(&ModuleId::Capture);
    let active_id = binding.and_then(|b| {
        if vision {
            b.vision_model_id.as_deref()
        } else {
            b.model_id(selected_kind)
        }
    });
    let categories: &[(&str, &str)] = match selected_kind {
        ModelKind::Translation if vision => &[
            ("本地模型", "Local models"),
            ("云端服务", "Cloud services"),
            ("免费引擎", "Free engines"),
            ("仅识别文字", "OCR only"),
        ],
        ModelKind::Translation => &[
            ("免费引擎", "Free engines"),
            ("本地模型", "Local models"),
            ("云端服务", "Cloud services"),
        ],
        ModelKind::Ocr => &[("本地离线", "Local OCR"), ("云端 OCR", "Cloud OCR")],
    };
    let needs_confirmation = module.is_some_and(|id| match selected_kind {
        ModelKind::Translation => snapshot.unconfirmed_translation_modules.contains(&id),
        ModelKind::Ocr => snapshot.pool.unconfirmed_ocr_modules().contains(&id),
    });
    list(
        categories
            .iter()
            .enumerate()
            .filter_map(|(group, (zh, en))| {
                let mut rows = snapshot
                    .pool
                    .assets()
                    .iter()
                    .filter(|asset| {
                        if vision {
                            if asset.kind == ModelKind::Ocr {
                                group == 3
                            } else {
                                (category(asset) + 2) % 3 == group
                            }
                        } else {
                            asset.kind == selected_kind && category(asset) == group
                        }
                    })
                    .filter(|asset| cfg!(windows) || asset.provider_key != "windows-native-ocr")
                    .map(|asset| {
                        let mut row =
                            model_row(snapshot, asset, active_id, needs_confirmation, english);
                        if vision {
                            let issue = ProviderRegistry::vision_support(asset).err();
                            let managed = asset.vision_package().is_some();
                            row.selectable = row.ready && issue.is_none();
                            row.reason = vision_note(
                                issue,
                                row.ready,
                                managed,
                                snapshot.verified_images.contains(&asset.id),
                                english,
                            )
                            .into();
                            row.current &= row.selectable;
                            row.image_test = row.selectable;
                            row.testable = row.image_test;
                            if !managed {
                                row.summary = SharedString::default();
                            }
                            if !row.selectable && !managed {
                                row.badge = SharedString::default();
                                row.downloadable = false;
                            }
                            if asset.kind == ModelKind::Ocr {
                                row.configurable = false;
                                row.removable = false;
                                row.downloadable = false;
                            }
                        }
                        row
                    })
                    .collect::<Vec<_>>();
                if vision {
                    rows.sort_by_key(|row| {
                        (
                            !row.current,
                            !row.selectable,
                            !row.downloadable,
                            !row.removable,
                        )
                    });
                }
                (!rows.is_empty()).then(|| ModelGroup {
                    title: tr(english, zh, en).into(),
                    rows: list(rows),
                })
            }),
    )
}

fn is_local_endpoint(asset: &ModelAsset) -> bool {
    ProviderRegistry::find(&asset.provider_key).is_some_and(|d| d.requires_endpoint)
        && asset
            .endpoint
            .as_deref()
            .is_some_and(|url| bs_core::validate_endpoint_url(url, true).is_ok())
}

fn category(asset: &ModelAsset) -> usize {
    if !asset.is_built_in && is_local_endpoint(asset) {
        return usize::from(asset.kind == ModelKind::Translation);
    }
    match (asset.kind, asset.source) {
        (ModelKind::Translation, ModelSource::Free) => 0,
        (ModelKind::Translation, ModelSource::Cloud) => 2,
        (ModelKind::Translation, _) | (ModelKind::Ocr, ModelSource::Cloud) => 1,
        (ModelKind::Ocr, _) => 0,
    }
}

fn model_row(
    snapshot: &AppSnapshot,
    asset: &ModelAsset,
    active_id: Option<&str>,
    needs_confirmation: bool,
    english: bool,
) -> ModelRowItem {
    let descriptor = ProviderRegistry::find(&asset.provider_key);
    let ready = snapshot.model_ready(asset);
    let needs_base = asset.provider_key == bs_core::catalog::RAPID_MULTILANG
        && !ready
        && matches!(
            asset.install_state,
            ModelInstallState::Ready | ModelInstallState::Imported
        )
        && snapshot.model_files.rapid_recognizers.contains(&asset.id)
        && snapshot
            .model_files
            .rapid_missing
            .get(bs_core::catalog::RAPID_DEFAULT)
            .is_some_and(|files| !files.is_empty());
    let status = match asset.install_state {
        _ if needs_base => tr(english, "需先安装基础包", "Needs base package"),
        ModelInstallState::Downloading => tr(english, "下载中", "Downloading"),
        ModelInstallState::Error => tr(english, "安装失败", "Install failed"),
        ModelInstallState::Imported if ready => tr(english, "已导入", "Imported"),
        _ if ready => tr(english, "就绪", "Ready"),
        _ if asset.source == ModelSource::LocalManaged => tr(english, "未安装", "Not installed"),
        _ => tr(english, "待配置", "Needs setup"),
    };
    let mut summary = if english {
        if asset.estimated_latency_label == "取决于网络" {
            "Network dependent"
        } else {
            "Device dependent"
        }
    } else {
        &asset.estimated_latency_label
    }
    .to_owned();
    if let Some(count) = asset.language_count {
        summary.push_str(&format!(
            " · {count}{}",
            tr(english, " 种语言", " languages")
        ));
    }
    if let Some(bytes) = asset.size_bytes.filter(|bytes| *bytes > 0) {
        if asset.provider_key == "local-gguf" && bytes >= 1_000_000_000 {
            summary.push_str(&format!(" · {:.2} GB", bytes as f64 / 1_000_000_000.0));
        } else {
            let divisor = if asset.has_rapid_package() {
                1_048_576.0
            } else {
                1_000_000.0
            };
            summary.push_str(&format!(" · {:.0} MB", bytes as f64 / divisor));
        }
    }
    ModelRowItem {
        id: asset.id.as_str().into(),
        name: labels::model_name(asset, english).into(),
        badge: labels::badge(asset.badge.as_deref().unwrap_or_default(), english).into(),
        description: labels::description(asset, english).into(),
        summary: summary.into(),
        status: status.into(),
        ready,
        selectable: ready,
        needs_base,
        reason: if needs_base {
            tr(english, "需先安装 RapidOCR 离线基础包，或改用独立的高精度包。", "Install the RapidOCR base package first, or use the standalone high-accuracy package.").into()
        } else {
            SharedString::default()
        },
        image_test: false,
        current: ready && Some(asset.id.as_str()) == active_id,
        needs_confirmation,
        configurable: descriptor.is_some_and(|_| ProviderRegistry::is_configurable(asset)),
        testable: descriptor.is_some()
            && (asset.provider_key != bs_core::catalog::RAPID_MULTILANG || ready),
        removable: !asset.is_built_in && !asset.is_mandatory,
        removal_modules: snapshot
            .pool
            .modules_using_asset(asset)
            .map(|module| module_title(module, english))
            .collect::<Vec<_>>()
            .join(tr(english, "、", ", "))
            .into(),
        downloadable: asset.is_downloadable(),
    }
}

pub(crate) fn history_kind(index: i32) -> Option<HistorySourceKind> {
    match index {
        1 => Some(HistorySourceKind::Capture),
        2 => Some(HistorySourceKind::IoText),
        3 => Some(HistorySourceKind::IoImage),
        4 => Some(HistorySourceKind::IoDocument),
        5 => Some(HistorySourceKind::Selection),
        _ => None,
    }
}

fn history_source(kind: HistorySourceKind, english: bool) -> &'static str {
    match kind {
        HistorySourceKind::Capture => tr(english, "截图", "Capture"),
        HistorySourceKind::IoText => tr(english, "窗口翻译 · 文字", "Window Translate · Text"),
        HistorySourceKind::IoImage => tr(english, "窗口翻译 · 图片", "Window Translate · Image"),
        HistorySourceKind::IoDocument => {
            tr(english, "窗口翻译 · 文档", "Window Translate · Document")
        }
        HistorySourceKind::Selection => tr(english, "划词", "Selection"),
    }
}

pub(crate) fn history_rows(entries: &[HistoryEntry], english: bool) -> ModelRc<HistoryRowItem> {
    let now = chrono::Utc::now().timestamp_millis();
    list(entries.iter().map(|entry| {
        let minutes = now.saturating_sub(entry.created_at_utc_ms) / 60_000;
        let date = match minutes {
            0 => tr(english, "刚刚", "Just now").to_owned(),
            1..60 if english => format!("{minutes} min ago"),
            1..60 => format!("{minutes} 分钟前"),
            60..1440 if english => format!("{} h ago", minutes / 60),
            60..1440 => format!("{} 小时前", minutes / 60),
            _ => chrono::DateTime::from_timestamp_millis(entry.created_at_utc_ms)
                .map(|date| date.format("%m-%d %H:%M UTC").to_string())
                .unwrap_or_default(),
        };
        let preview = entry
            .content
            .source_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        HistoryRowItem {
            id: entry.id.as_str().into(),
            preview: preview.chars().take(90).collect::<String>().into(),
            source: history_source(entry.content.source_kind, english).into(),
            date: date.into(),
        }
    }))
}

pub(crate) fn history_detail(entry: Option<&HistoryEntry>, english: bool) -> HistoryDetail {
    let Some(entry) = entry else {
        return HistoryDetail::default();
    };
    let content = &entry.content;
    let summary = format!(
        "{} · {} → {} · {} ms",
        content.translation_model,
        content.source_language,
        content.target_language,
        content.latency_ms
    );
    HistoryDetail {
        id: entry.id.as_str().into(),
        source: history_source(content.source_kind, english).into(),
        source_text: content.source_text.as_str().into(),
        translation: content.translated_text.as_str().into(),
        summary: summary.into(),
        path: content
            .result_file_path
            .as_ref()
            .map_or_else(SharedString::default, |path| {
                path.to_string_lossy().as_ref().into()
            }),
    }
}
