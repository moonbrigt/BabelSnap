//! One short-lived local recognition for repeated actions on the same pinned frame.
//! Arc identity is intentional: equal dimensions or a repeated selection do not prove
//! identical pixels. A weak reference also forces Arc::make_mut to detach on edit.
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use bs_core::{ModelAsset, OcrResult};
use bs_platform::CapturedFrame;
use tokio::sync::watch;

use crate::RapidOcrStatus;

const KEEP_FOR: Duration = Duration::from_secs(30);

struct Entry {
    frame: Weak<CapturedFrame>,
    model: ModelAsset,
    language: String,
    session: Option<watch::Receiver<RapidOcrStatus>>,
    result: OcrResult,
    saved: Instant,
}

impl Entry {
    fn valid(&self) -> bool {
        self.frame.strong_count() > 0
            && self.saved.elapsed() < KEEP_FOR
            && self
                .session
                .as_ref()
                .is_none_or(|state| matches!(state.has_changed(), Ok(false)))
    }
}

#[derive(Default)]
pub(super) struct RecentFrame(Arc<Mutex<Option<Arc<Entry>>>>);

impl RecentFrame {
    pub fn clear(&self) {
        *self.0.lock().expect("recent OCR") = None;
    }

    pub fn lookup(
        &self,
        frame: &Arc<CapturedFrame>,
        model: &ModelAsset,
        language: &str,
    ) -> Option<OcrResult> {
        let mut recent = self.0.lock().expect("recent OCR");
        let entry = recent.as_ref()?;
        if !entry.valid()
            || !entry.frame.ptr_eq(&Arc::downgrade(frame))
            || &entry.model != model
            || entry.language != language
        {
            *recent = None;
            return None;
        }
        Some(entry.result.clone())
    }

    pub fn save(
        &self,
        frame: &Arc<CapturedFrame>,
        model: ModelAsset,
        language: &str,
        session: Option<watch::Receiver<RapidOcrStatus>>,
        result: &OcrResult,
    ) {
        if Arc::strong_count(frame) == 1
            || result.full_text.is_empty()
            || result.engine_id != model.id
        {
            return;
        }
        let entry = Arc::new(Entry {
            frame: Arc::downgrade(frame),
            model,
            language: language.into(),
            session,
            result: result.clone(),
            saved: Instant::now(),
        });
        if !entry.valid() {
            return;
        }
        let weak = Arc::downgrade(&entry);
        *self.0.lock().expect("recent OCR") = Some(entry);
        let slot = Arc::downgrade(&self.0);
        // Never retain the source image. Release the text even with no further input.
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(entry) = weak.upgrade() else { break };
                if entry.valid() {
                    continue;
                }
                if let Some(slot) = slot.upgrade() {
                    slot.lock()
                        .expect("recent OCR")
                        .take_if(|cached| Arc::ptr_eq(cached, &entry));
                }
                break;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::{ModelPoolCatalog, catalog::WINDOWS_NATIVE_OCR};

    #[tokio::test]
    async fn native_cache_rejects_another_language_model_or_fallback() {
        let cache = RecentFrame::default();
        let model = ModelPoolCatalog::default_assets()
            .into_iter()
            .find(|asset| asset.id == WINDOWS_NATIVE_OCR)
            .unwrap();
        let frame = Arc::new(CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        });
        let mut result = OcrResult {
            lines: Vec::new(),
            word_pairs: Vec::new(),
            full_text: "test".into(),
            engine_id: model.id.clone(),
            engine_name: model.name.clone(),
            latency_ms: 3,
        };
        let save =
            |result: &OcrResult| cache.save(&frame.clone(), model.clone(), "en", None, result);
        save(&result);
        assert!(cache.lookup(&frame, &model, "en").is_some());
        assert!(cache.lookup(&frame, &model, "ja").is_none());
        save(&result);
        let mut another = model.clone();
        another.id = "changed".into();
        assert!(cache.lookup(&frame, &another, "en").is_none());
        result.engine_id = "fallback".into();
        save(&result);
        assert!(cache.lookup(&frame, &model, "en").is_none());
    }

    #[tokio::test]
    async fn a_reload_during_layout_invalidates_the_result_even_when_the_id_is_unchanged() {
        let model = ModelPoolCatalog::default_assets()
            .into_iter()
            .find(|asset| asset.id == bs_core::catalog::RAPID_DEFAULT)
            .unwrap();
        let frame = Arc::new(CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        });
        let result = OcrResult {
            lines: Vec::new(),
            word_pairs: Vec::new(),
            full_text: "old model".into(),
            engine_id: model.id.clone(),
            engine_name: model.name.clone(),
            latency_ms: 3,
        };
        let (status, during_recognition) = watch::channel(RapidOcrStatus {
            loaded: true,
            model_id: Some(model.id.clone()),
            idle_unload_secs: 120,
        });
        status.send_modify(|state| state.loaded = false);
        status.send_modify(|state| state.loaded = true);
        let cache = RecentFrame::default();
        cache.save(
            &frame.clone(),
            model.clone(),
            "en",
            Some(during_recognition),
            &result,
        );
        assert!(cache.lookup(&frame, &model, "en").is_none());
    }
}
