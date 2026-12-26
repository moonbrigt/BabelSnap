use bs_core::{
    CoreError, ModelKind, ModelPoolState, ModuleBinding, ModuleId, TRANSLATION_LANGUAGES,
    catalog::{RAPID_DEFAULT, WINDOWS_NATIVE_OCR},
};

const OCR_MODULES: [ModuleId; 3] = [
    ModuleId::Capture,
    ModuleId::IoTranslate,
    ModuleId::SilentOcr,
];

#[test]
fn snapshots_share_unchanged_data_and_isolate_transient_status_and_binding_edits() {
    use bs_core::ModelInstallState;
    let original = ModelPoolState::default()
        .into_module_bindings()
        .with_unconfirmed([ModuleId::Capture].into())
        .unwrap()
        .with_unconfirmed_ocr([ModuleId::SilentOcr].into())
        .unwrap();
    let snapshot = original.clone().with_install_states(|a| a.install_state);
    assert!(std::ptr::eq(snapshot.assets(), original.assets()));
    assert!(std::ptr::eq(snapshot.bindings(), original.bindings()));

    let mut binding = snapshot.bindings()[&ModuleId::IoTranslate].clone();
    binding.target_language = "de".into();
    let edited = snapshot.bind_module(binding).unwrap();
    assert!(std::ptr::eq(edited.assets(), original.assets()));
    assert_ne!(edited.bindings(), original.bindings());
    let busy = snapshot.with_install_states(|a| {
        if a.id == RAPID_DEFAULT {
            ModelInstallState::Downloading
        } else {
            a.install_state
        }
    });
    assert_eq!(
        busy.asset(RAPID_DEFAULT).unwrap().install_state,
        ModelInstallState::Downloading
    );
    assert_ne!(
        original.asset(RAPID_DEFAULT).unwrap().install_state,
        ModelInstallState::Downloading
    );
    assert!(std::ptr::eq(busy.bindings(), original.bindings()));
    for state in [&original, &edited, &busy] {
        assert!(
            state
                .resolve_module_translation(ModuleId::Capture)
                .is_none()
        );
        assert!(state.resolve_module_ocr(ModuleId::SilentOcr).is_none());
    }
}

#[test]
fn language_choices_are_valid_independently_in_every_translation_module() {
    let pool = ModelPoolState::default();
    assert_eq!(TRANSLATION_LANGUAGES[0], "auto");
    for module in ModuleBinding::MODULES {
        let mut binding = ModuleBinding::default_for(module).unwrap();
        for source in TRANSLATION_LANGUAGES {
            binding.source_language = source.into();
            for &target in &TRANSLATION_LANGUAGES[1..] {
                binding.target_language = target.into();
                let configured = pool.bind_module(binding.clone()).unwrap();
                for (&other, original) in pool.bindings() {
                    let expected = if other == module { &binding } else { original };
                    assert_eq!(&configured.bindings()[&other], expected);
                }
            }
        }
        for invalid in ["auto", "", "unknown"] {
            binding.target_language = invalid.into();
            assert_eq!(
                pool.bind_module(binding.clone()),
                Err(CoreError::InvalidBinding)
            );
        }
    }
}

#[test]
fn fresh_modules_follow_changes_to_both_global_defaults() {
    let pool = ModelPoolState::default();
    let initial_ocr = if cfg!(windows) {
        WINDOWS_NATIVE_OCR
    } else {
        RAPID_DEFAULT
    };
    for (pool, translation, ocr) in [
        (pool.clone(), "volcengine-free", initial_ocr),
        (
            pool.with_default(ModelKind::Translation, "bing-free")
                .unwrap()
                .with_default(ModelKind::Ocr, "baidu-ocr")
                .unwrap(),
            "bing-free",
            "baidu-ocr",
        ),
    ] {
        for module in ModuleBinding::MODULES {
            let resolved = pool.resolve_module_translation(module).unwrap();
            assert_eq!(resolved.asset.id, translation);
            assert!(resolved.follows_default);
        }
        for module in OCR_MODULES {
            let resolved = pool.resolve_module_ocr(module).unwrap();
            assert_eq!(resolved.asset.id, ocr);
            assert!(resolved.follows_default);
        }
        assert!(
            pool.resolve_module_translation(ModuleId::SilentOcr)
                .is_none()
        );
        assert!(
            pool.resolve_module_ocr(ModuleId::SelectionTranslate)
                .is_none()
        );
    }
}

#[test]
fn overrides_are_independent_and_can_resume_inheritance() {
    let selection = ModuleId::SelectionTranslate;
    let silent = ModuleId::SilentOcr;
    let mut selection_binding = ModuleBinding::default_for(selection).unwrap();
    selection_binding.translation_model_id = Some("bing-free".into());
    selection_binding.target_language = "en".into();
    let mut silent_binding = ModuleBinding::default_for(silent).unwrap();
    silent_binding.ocr_model_id = Some(RAPID_DEFAULT.into());
    let pool = ModelPoolState::default()
        .bind_module(selection_binding.clone())
        .unwrap()
        .bind_module(silent_binding.clone())
        .unwrap()
        .with_default(ModelKind::Translation, "deepl")
        .unwrap()
        .with_default(ModelKind::Ocr, "baidu-ocr")
        .unwrap();

    let translation = pool.resolve_module_translation(selection).unwrap();
    assert_eq!(translation.asset.id, "bing-free");
    assert!(!translation.follows_default);
    let ocr = pool.resolve_module_ocr(silent).unwrap();
    assert_eq!(ocr.asset.id, RAPID_DEFAULT);
    assert!(!ocr.follows_default);
    for module in [ModuleId::Capture, ModuleId::IoTranslate] {
        assert_eq!(
            pool.resolve_module_translation(module).unwrap().asset.id,
            "deepl"
        );
        assert_eq!(
            pool.resolve_module_ocr(module).unwrap().asset.id,
            "baidu-ocr"
        );
    }

    selection_binding.translation_model_id = None;
    silent_binding.ocr_model_id = None;
    let pool = pool
        .bind_module(selection_binding)
        .unwrap()
        .bind_module(silent_binding)
        .unwrap();
    let translation = pool.resolve_module_translation(selection).unwrap();
    assert_eq!(translation.asset.id, "deepl");
    assert!(translation.follows_default);
    assert_eq!(pool.bindings()[&selection].target_language, "en");
    let ocr = pool.resolve_module_ocr(silent).unwrap();
    assert_eq!(ocr.asset.id, "baidu-ocr");
    assert!(ocr.follows_default);
}
