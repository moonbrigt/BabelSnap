use crate::controller::{AppResult, AppService};
use bs_core::{HistorySourceKind, ModuleId, NewHistoryEntry};
use bs_docs::{ImageTranslationResult, ImageTranslationService};
use bs_platform::CapturedFrame;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
const MODULE: ModuleId = ModuleId::Capture;
impl AppService {
    pub(crate) async fn translate_capture(
        &self,
        frame: Arc<CapturedFrame>,
    ) -> AppResult<ImageTranslationResult> {
        self.settings.pool_for_translation(MODULE)?;
        let binding = self.binding(MODULE)?;
        let net = self.network()?;
        let cancel = CancellationToken::new();
        let _on_drop = cancel.clone().drop_guard();
        let result = ImageTranslationService::new(&self.settings, &net.ocr, &net.router)
            .translate_frame(
                MODULE,
                frame,
                &binding.source_language,
                &binding.target_language,
                &cancel,
            )
            .await?;
        self.record_translation(&NewHistoryEntry {
            source_kind: HistorySourceKind::Capture,
            source_app: Some("BabelSnap".into()),
            source_language: result.detected_source_language.clone(),
            target_language: binding.target_language,
            source_text: result.source_text.clone(),
            translated_text: result.translated_text.clone(),
            translation_model: result.model_name.clone(),
            ocr_engine_name: Some(result.ocr_name.clone()),
            latency_ms: result.latency_ms as _,
            result_file_path: None,
        })?;
        Ok(result)
    }
}
