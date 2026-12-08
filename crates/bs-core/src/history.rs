use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistorySourceKind {
    Capture,
    IoText,
    IoImage,
    IoDocument,
    Selection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewHistoryEntry {
    pub source_kind: HistorySourceKind,
    pub source_app: Option<String>,
    pub source_language: String,
    pub target_language: String,
    pub source_text: String,
    pub translated_text: String,
    pub translation_model: String,
    pub ocr_engine_name: Option<String>,
    pub latency_ms: i64,
    pub result_file_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub created_at_utc_ms: i64,
    #[serde(flatten)]
    pub content: NewHistoryEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuery {
    pub search: Option<String>,
    pub source_kind: Option<HistorySourceKind>,
    pub limit: usize,
    pub offset: usize,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            search: None,
            source_kind: None,
            limit: 50,
            offset: 0,
        }
    }
}
