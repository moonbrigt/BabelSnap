use bs_core::{
    GeneralSettings, HistoryEntry, HistoryRetention, HistorySourceKind, LabsCatalog, ModelAsset,
    ModelInstallState, ModelKind, ModelSource, ModuleId, ProviderRegistry,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::{
    ActiveBindingInfo, GeneralState, HistoryDetail, HistoryRowItem, LabCardItem, LabCardPair,
    ModelGroup, ModelRowItem, PoolKind, UiPage, controller::AppSnapshot, labels,
};

pub(crate) const LANGUAGE_CODES: [&str; 10] = [
    "auto", "zh-Hans", "zh-Hant", "en", "ja", "ko", "fr", "de", "es", "ru",
];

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

pub(crate) fn labs(
    snapshot: &AppSnapshot,
    english: bool,
    search: &str,
    category: i32,
) -> (ModelRc<LabCardItem>, ModelRc<LabCardPair>) {
    let mut navigation = Vec::new();
    let mut matches = Vec::new();
    let search = search.trim().to_lowercase();
    for feature in LabsCatalog::all() {
        let (group, category_zh, category_en) = match feature.id {
            ModuleId::Capture
            | ModuleId::SilentOcr
            | ModuleId::IoTranslate
            | ModuleId::SelectionTranslate => (1, "翻译", "Translation"),
            ModuleId::History => (2, "历史记录", "History"),
            ModuleId::Developer => (3, feature.category_zh, feature.category_en),
        };
        let item = LabCardItem {
            page: page(feature.id),
            title: tr(english, feature.title_zh, feature.title_en).into(),
            description: tr(english, feature.description_zh, feature.description_en).into(),
            category: tr(english, category_zh, category_en).into(),
            enabled: snapshot.labs.is_enabled(feature.id),
        };
        if item.enabled && feature.shows_in_sidebar() {
            navigation.push(item.clone());
        }
        if (category == 0 || category == group)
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

    (
        list(navigation),
        list(matches.chunks(2).map(|pair| LabCardPair {
            first: pair[0].clone(),
            second: pair.get(1).cloned().unwrap_or_default(),
            has_second: pair.len() == 2,
        })),
    )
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
    ActiveBindingInfo {
        translation: snapshot
            .pool
            .resolve_module_translation(module)
            .map_or_else(SharedString::default, |resolved| {
                binding_label(
                    labels::model_name(resolved.asset, english),
                    resolved.follows_default,
                    english,
                )
            }),
        ocr: ocr_binding_label(snapshot, module, english),
        source_index: source_index(&binding.source_language),
        target_index: target_index(&binding.target_language),
        unconfirmed: snapshot.unconfirmed_translation_modules.contains(&module),
    }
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
            binding_label(name, ocr.binding.follows_default, english)
        })
}

fn binding_label(name: &str, follows: bool, english: bool) -> SharedString {
    if follows {
        format!("{} · {name}", tr(english, "跟随默认", "Follows default")).into()
    } else {
        name.into()
    }
}

pub(crate) fn default_name(snapshot: &AppSnapshot, kind: ModelKind, english: bool) -> SharedString {
    snapshot
        .pool
        .asset(snapshot.pool.defaults().binding(kind))
        .map_or_else(
            |_| SharedString::default(),
            |asset| labels::model_name(asset, english).into(),
        )
}

pub(crate) fn pool_groups(
    snapshot: &AppSnapshot,
    selected_kind: ModelKind,
    module: Option<ModuleId>,
    english: bool,
) -> ModelRc<ModelGroup> {
    let binding = module.and_then(|id| snapshot.pool.bindings().get(&id));
    let active_id = binding.map_or_else(
        || Some(snapshot.pool.defaults().binding(selected_kind)),
        |binding| match selected_kind {
            ModelKind::Translation => binding.translation_model_id.as_deref(),
            ModelKind::Ocr => binding.ocr_model_id.as_deref(),
        },
    );
    let categories: &[(&str, &str)] = match selected_kind {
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
                let rows = snapshot
                    .pool
                    .assets()
                    .iter()
                    .filter(|asset| asset.kind == selected_kind && category(asset) == group)
                    .filter(|asset| cfg!(windows) || asset.provider_key != "windows-native-ocr")
                    .map(|asset| {
                        let mut row =
                            model_row(snapshot, asset, active_id, needs_confirmation, english);
                        if module.is_none() && Some(asset.id.as_str()) == active_id {
                            row.current = true;
                        }
                        row
                    })
                    .collect::<Vec<_>>();
                (!rows.is_empty()).then(|| ModelGroup {
                    title: tr(english, zh, en).into(),
                    rows: list(rows),
                })
            }),
    )
}

fn category(asset: &ModelAsset) -> usize {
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
    let status = match asset.install_state {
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
        let divisor = if asset.has_rapid_package() {
            1_048_576.0
        } else {
            1_000_000.0
        };
        summary.push_str(&format!(" · {:.0} MB", bytes as f64 / divisor));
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
        current: ready && Some(asset.id.as_str()) == active_id,
        needs_confirmation,
        configurable: descriptor.is_some_and(|_| ProviderRegistry::is_configurable(asset)),
        testable: descriptor.is_some(),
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
