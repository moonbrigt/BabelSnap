use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ModuleId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureCategory {
    Translation,
    History,
    Diagnostics,
    Capture,
}

impl FeatureCategory {
    pub const ALL: [Self; 4] = [
        Self::Translation,
        Self::History,
        Self::Diagnostics,
        Self::Capture,
    ];

    pub fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Translation => ("翻译", "Translation"),
            Self::History => ("历史记录", "History"),
            Self::Diagnostics => ("诊断", "Diagnostics"),
            Self::Capture => ("截图", "Capture"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabsFeature {
    pub id: ModuleId,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub category: FeatureCategory,
    pub description_zh: &'static str,
    pub description_en: &'static str,
    pub sort_order: u8,
    pub default_enabled: bool,
}

pub struct LabsCatalog;

impl LabsCatalog {
    pub fn all() -> &'static [LabsFeature] {
        &[
            LabsFeature {
                id: ModuleId::Capture,
                title_zh: "翻译截图",
                title_en: "Capture & translate",
                category: FeatureCategory::Capture,
                description_zh: "框选屏幕，标注、钉图、长截图或原位翻译",
                description_en: "Select a region to annotate, pin, capture a scrolling page or translate in place.",
                sort_order: 1,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::IoTranslate,
                title_zh: "窗口翻译",
                title_en: "Window Translate",
                category: FeatureCategory::Translation,
                description_zh: "翻译文字、图片和 Office 或 PDF 文档，并保存结果",
                description_en: "Translate and save text, images, Office files and PDFs.",
                sort_order: 2,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::SelectionTranslate,
                title_zh: "划词翻译",
                title_en: "Selection translation",
                category: FeatureCategory::Translation,
                description_zh: "在其他应用中划选文字，用修饰键、快捷键或浮标查看译文",
                description_en: "Translate selected text in other apps with a modifier, shortcut or floating button.",
                sort_order: 3,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::History,
                title_zh: "历史记录",
                title_en: "History",
                category: FeatureCategory::History,
                description_zh: "搜索并复制本地译文。保留期限在通用设置中调整",
                description_en: "Search and copy local translations. Set retention in General.",
                sort_order: 4,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::Developer,
                title_zh: "开发者模式",
                title_en: "Developer mode",
                category: FeatureCategory::Diagnostics,
                description_zh: "查看运行状态和脱敏诊断日志。关闭后停止记录",
                description_en: "Inspect runtime status and sanitized logs. Turn off to stop logging.",
                sort_order: 5,
                default_enabled: false,
            },
            LabsFeature {
                id: ModuleId::SilentOcr,
                title_zh: "静默截图 OCR",
                title_en: "Silent Screenshot OCR",
                category: FeatureCategory::Capture,
                description_zh: "用快捷键框选，松手即识别文字并复制，不弹窗",
                description_en: "Use a shortcut to select a region and copy recognized text without opening a window.",
                sort_order: 6,
                default_enabled: false,
            },
        ]
    }
}

impl LabsFeature {
    pub fn has_settings(&self) -> bool {
        matches!(self.id, ModuleId::Capture | ModuleId::SelectionTranslate)
    }

    pub fn shows_in_sidebar(&self) -> bool {
        self.id != ModuleId::SilentOcr
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabsState {
    #[serde(default)]
    enabled_by_feature: BTreeMap<ModuleId, bool>,
}

impl Default for LabsState {
    fn default() -> Self {
        Self {
            enabled_by_feature: LabsCatalog::all()
                .iter()
                .map(|feature| (feature.id, feature.default_enabled))
                .collect(),
        }
    }
}

impl LabsState {
    pub fn is_enabled(&self, id: ModuleId) -> bool {
        self.enabled_by_feature
            .get(&id)
            .copied()
            .unwrap_or_else(|| {
                LabsCatalog::all()
                    .iter()
                    .any(|feature| feature.id == id && feature.default_enabled)
            })
    }

    pub fn with_toggle(&self, id: ModuleId, enabled: bool) -> Self {
        let mut state = self.clone();
        state.enabled_by_feature.insert(id, enabled);
        state
    }
}
