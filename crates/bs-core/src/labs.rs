use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ModuleId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabsFeature {
    pub id: ModuleId,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub category_zh: &'static str,
    pub category_en: &'static str,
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
                category_zh: "截图",
                category_en: "Capture",
                description_zh: "框选截图、7 类标注、长截图、钉图与原位译图",
                description_en: "Region capture, seven annotation tools, scrolling capture, pinned images, and in-place translation",
                sort_order: 1,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::IoTranslate,
                title_zh: "输入输出翻译",
                title_en: "Input & output translation",
                category_zh: "翻译",
                category_en: "Translation",
                description_zh: "双栏文字、图片与文档（docx/pdf/pptx/xlsx）翻译及结果保存",
                description_en: "Side-by-side text translation, image and document translation (DOCX, PDF, PPTX, XLSX), and result saving",
                sort_order: 2,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::SelectionTranslate,
                title_zh: "划词翻译",
                title_en: "Selection translation",
                category_zh: "翻译",
                category_en: "Translation",
                description_zh: "按住快捷键或浮标划词即翻，弹出轻量译文窗口",
                description_en: "Translate selected text with a shortcut or floating button and view it in a popup",
                sort_order: 3,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::History,
                title_zh: "历史记录",
                title_en: "History",
                category_zh: "记录",
                category_en: "Records",
                description_zh: "统一保存并检索截图、输入输出与划词的翻译历史",
                description_en: "Save and search capture, input and output, and selection translations",
                sort_order: 4,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::Developer,
                title_zh: "开发者模式",
                title_en: "Developer mode",
                category_zh: "诊断",
                category_en: "Diagnostics",
                description_zh: "记录脱敏诊断日志，排查划词、截图帧率与识别问题（关闭时零开销）",
                description_en: "Record sanitized diagnostics for selection, capture FPS, and OCR (zero overhead when off)",
                sort_order: 5,
                default_enabled: false,
            },
        ]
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
