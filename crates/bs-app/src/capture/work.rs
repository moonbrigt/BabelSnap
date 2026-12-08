use crate::controller::{AppResult, AppService};
use bs_core::{HistorySourceKind, ModuleId, NewHistoryEntry};
use bs_docs::ImageTranslationResult;
use bs_providers::TranslationRequest;
use std::sync::Arc;
use tokio::sync::oneshot;

pub struct RecognizedText {
    pub text: String,
    pub lines: Vec<bs_core::OcrLine>,
    #[cfg(windows)]
    pub engine: String,
}

pub enum CaptureWork {
    Recognize(Vec<u8>, oneshot::Sender<AppResult<RecognizedText>>),
    Translate(Vec<u8>, oneshot::Sender<AppResult<ImageTranslationResult>>),
    Text(ModuleId, String, oneshot::Sender<AppResult<String>>),
}
const MODULE: ModuleId = ModuleId::Capture;
impl CaptureWork {
    pub fn start(self, service: Arc<AppService>) {
        tokio::spawn(async move {
            match self {
                Self::Recognize(bytes, mut reply) => {
                    let work = async {
                        let ocr = service.network()?.ocr.recognize(MODULE, &bytes).await?;
                        Ok(RecognizedText {
                            text: ocr.full_text,
                            lines: ocr.lines,
                            #[cfg(windows)]
                            engine: ocr.engine_name,
                        })
                    };
                    tokio::select! {
                        biased;
                        _ = reply.closed() => {}
                        result = work => { let _ = reply.send(result); }
                    }
                }
                Self::Translate(bytes, mut reply) => {
                    tokio::select! {
                        biased;
                        _ = reply.closed() => {},
                        result = service.translate_capture(bytes) => { let _ = reply.send(result); }
                    }
                }
                Self::Text(module, text, reply) => {
                    let result = async {
                        service.settings.pool_for_translation(module)?;
                        let b = service.binding(module)?;
                        let result = service
                            .network()?
                            .router
                            .translate(&TranslationRequest {
                                text: text.clone(),
                                source_language: b.source_language,
                                target_language: b.target_language.clone(),
                                model_id: Some(b.translation_model_id),
                                module_id: Some(module),
                            })
                            .await?;
                        service.record_translation(&NewHistoryEntry {
                            source_kind: if module == ModuleId::IoTranslate {
                                HistorySourceKind::IoImage
                            } else {
                                HistorySourceKind::Capture
                            },
                            source_app: Some("BabelSnap".into()),
                            source_language: result.detected_source_language,
                            target_language: b.target_language,
                            source_text: text,
                            translated_text: result.translated_text.clone(),
                            translation_model: result.model_name,
                            ocr_engine_name: None,
                            latency_ms: result.latency_ms as _,
                            result_file_path: None,
                        })?;
                        Ok(result.translated_text)
                    }
                    .await;
                    let _ = reply.send(result);
                }
            }
        });
    }
}
