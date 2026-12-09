use bs_core::{GeneralSettings, update::*};
use url::Url;

#[test]
fn verifies_exact_manifest_entries_and_rejects_invalid_input() {
    let hex = "A5".repeat(32);
    let manifest = parse_sha256_manifest(&format!("{hex}  App.exe\r\n{hex} *App.zip\n")).unwrap();
    let expected = manifest.expected("App.exe").unwrap();
    assert_eq!(expected, [0xa5; 32]);
    assert_eq!(verify_sha256(expected, [0xa5; 32]), Ok(()));
    assert_eq!(
        verify_sha256(expected, [0; 32]),
        Err(ChecksumError::Mismatch)
    );
    assert_eq!(manifest.expected("app.exe"), Err(ChecksumError::Missing));
    assert_eq!(manifest.expected("App"), Err(ChecksumError::Missing));
    for bad in [
        String::new(),
        "xyz  App.exe".into(),
        format!("{hex}x  App.exe"),
        hex.clone(),
        format!("{hex}  ../App.exe"),
        format!("{hex}  App.exe\n{hex}  App.exe"),
    ] {
        assert!(
            matches!(parse_sha256_manifest(&bad), Err(ChecksumError::Malformed)),
            "{bad}"
        );
    }
}

#[test]
fn validates_asset_origins_and_tags() {
    for host in [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "github-releases.githubusercontent.com",
    ] {
        assert!(is_trusted_asset_url(
            &Url::parse(&format!("https://{host}/asset")).unwrap()
        ));
    }
    for url in [
        "http://github.com/release",
        "https://github.com.evil.example/asset",
        "https://github.com@evil.example/asset",
        "https://user:password@github.com/asset",
        "https://github.com:8443/asset",
        "https://127.0.0.1/asset",
    ] {
        assert!(!is_trusted_asset_url(&Url::parse(url).unwrap()), "{url}");
    }
    for tag in ["v0.1.3", "v1.2.3-rc.1"] {
        assert!(valid_update_tag(tag));
    }
    for tag in [
        "../v1.0.0",
        "v0.1.3+../out",
        "v0.1.3/escape",
        "v0.1.3.",
        "v0.1.3..",
    ] {
        assert!(!valid_update_tag(tag));
    }
}

#[test]
fn legacy_settings_enable_updates_and_ignore_only_the_selected_version() {
    for json in [
        r#"{"ui_language":"zh-hans","start_on_login":false,"close_to_tray":true}"#,
        r#"{"ui_language":"zh-hans","close_to_tray":true,"local_model_idle_unload_secs":60,"rapidocr_idle_unload_secs":120}"#,
    ] {
        let mut settings: GeneralSettings = serde_json::from_str(json).unwrap();
        assert!(settings.auto_check_updates);
        assert!(settings.ignored_update_version.is_none());
        assert!(show_background_update(&settings, "v0.1.3"));
        settings.ignored_update_version = Some("v0.1.3".into());
        assert!(!show_background_update(&settings, "v0.1.3"));
        assert!(show_background_update(&settings, "v0.1.4"));
        settings.auto_check_updates = false;
        let settings: GeneralSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(!show_background_update(&settings, "v0.1.4"));
    }
}

#[test]
fn formats_notes_as_bounded_plain_text() {
    assert_eq!(
        format_release_notes("## Changes\r\n- **Fix** `text`\u{202e}"),
        "Changes\n• Fix text"
    );
    assert_eq!(format_release_notes(" \n\n"), "");
    assert!(
        format_release_notes(&"1234567890\n".repeat(6000))
            .chars()
            .count()
            <= 6002
    );
}
