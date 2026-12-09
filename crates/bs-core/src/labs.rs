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
                description_zh: "在侧栏显示截图入口，框选屏幕区域后可进行标注、钉图、长截图或原位翻译",
                description_en: "Show Capture in the sidebar. Select a screen region to annotate, pin, scroll-capture, or translate in place.",
                sort_order: 1,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::IoTranslate,
                title_zh: "窗口翻译",
                title_en: "Window Translate",
                category_zh: "翻译",
                category_en: "Translation",
                description_zh: "在侧栏显示翻译窗口，可直接输入文本，或导入图片与 Office/PDF 文档进行翻译和保存",
                description_en: "Show Window Translate in the sidebar. Type text or import images, Office files, or PDFs to translate and save.",
                sort_order: 2,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::SelectionTranslate,
                title_zh: "划词翻译",
                title_en: "Selection translation",
                category_zh: "翻译",
                category_en: "Translation",
                description_zh: "在其他应用中选中文字时，通过快捷键或浮标就地显示译文；关闭后同步注销相关热键与监听",
                description_en: "Show translations next to text selected in other apps via a shortcut or floating button. Turning this off unregisters the shortcut and listeners.",
                sort_order: 3,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::History,
                title_zh: "历史记录",
                title_en: "History",
                category_zh: "记录",
                category_en: "Records",
                description_zh: "在本地记录各模块的翻译结果，可在侧栏按关键词搜索并再次复制",
                description_en: "Keep translation results locally. Search them by keyword in the sidebar and copy them again.",
                sort_order: 4,
                default_enabled: true,
            },
            LabsFeature {
                id: ModuleId::Developer,
                title_zh: "开发者模式",
                title_en: "Developer mode",
                category_zh: "诊断",
                category_en: "Diagnostics",
                description_zh: "在侧栏显示运行环境与脱敏诊断日志，用于查看运行状态并导出排障信息；关闭时不记录日志",
                description_en: "Show the environment and sanitized logs in the sidebar to check status and export troubleshooting details. Turning this off stops logging.",
                sort_order: 5,
                default_enabled: false,
            },
            LabsFeature {
                id: ModuleId::SilentOcr,
                title_zh: "静默截图 OCR",
                title_en: "Silent Screenshot OCR",
                category_zh: "截图",
                category_en: "Capture",
                description_zh: "开启后按快捷键框选屏幕，松手自动识别文字并写入剪贴板，不弹出编辑窗口；关闭时同步注销热键",
                description_en: "Select any screen region with a hotkey to run OCR in the background and copy plain text to the clipboard without opening a window; unregisters its hotkey when turned off",
                sort_order: 6,
                default_enabled: false,
            },
        ]
    }
}

impl LabsFeature {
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
