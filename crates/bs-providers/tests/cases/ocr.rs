use bs_core::{ModelAsset, ModelPoolCatalog, OcrQuad};
use bs_providers::{
    ProviderError,
    ocr::{RemoteOcrContext, RemoteOcrEngines},
    signing::youdao_v3_sign,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::net::TcpListener;

use super::{APP_ID, KEY, KEY_FIELDS, MOCK_HOST, Mock, PAIR, Reply, Request, SECRET, body, fields};

const QUAD: &str = "10,20,40,20,40,35,10,35";
const IMAGE: &[u8] = b"synthetic-provider-image";
const TEXT: &str = "Hello OCR";

fn asset(provider: &str) -> ModelAsset {
    let mut model = ModelPoolCatalog::default_assets()
        .into_iter()
        .find(|a| a.provider_key == provider)
        .unwrap();
    model.endpoint = Some(MOCK_HOST.into());
    model.remote_model_name = (provider == "cloud-vision-ocr").then(|| "vision-fixture".into());
    model
}

fn context<'a>(
    asset: &'a ModelAsset,
    secrets: &'a BTreeMap<String, String>,
) -> RemoteOcrContext<'a> {
    RemoteOcrContext {
        asset,
        secrets,
        image_bytes: IMAGE,
        mime_type: "image/png",
        image_width: 220,
        image_height: 64,
    }
}

fn coordinates() -> Value {
    json!([{"x":10,"y":20},{"x":40,"y":20},{"x":40,"y":35},{"x":10,"y":35}])
}

fn output(provider: &str, text: &str) -> Value {
    match provider {
        "cloud-vision-ocr" => json!({"choices":[{"finish_reason":"stop","message":{
            "content":json!({"lines":[{"text":text,"points":coordinates()}]}).to_string()}}]}),
        "baidu-ocr" => {
            json!({"words_result":[{"words":text,"location":{"left":10,"top":20,"width":30,"height":15}}]})
        }
        "tencent-ocr" => json!({"Response":{"TextDetections":[{"DetectedText":text,"Confidence":93,
            "Polygon": [{"X":10,"Y":20},{"X":40,"Y":20},{"X":40,"Y":35},{"X":10,"Y":35}]}]}}),
        "aliyun-ocr" => {
            json!({"Code":"Success","Data":json!({"prism_wordsInfo":[{"word":text,"pos":coordinates()}]}).to_string()})
        }
        "youdao-ocr" => {
            json!({"errorCode":"0","Result":{"regions":[{"lines":[{"text":text,"boundingBox":QUAD}]}]}})
        }
        "google-vision-ocr" => json!({"responses":[{"textAnnotations":[
            {"description":text}, {"description":text,"boundingPoly":{"vertices":coordinates()}}]}]}),
        "ocr-space" => json!({"OCRExitCode":1,"ParsedResults":[{"TextOverlay":{"Lines":[{
            "LineText":text,"Words":[{"Left":10,"Top":20,"Width":30,"Height":15}]}]}}]}),
        _ => unreachable!(),
    }
}

fn verify_request(provider: &str, r: &Request) {
    assert_eq!(r.method, "POST");
    let json_image = || body(r);
    match provider {
        "cloud-vision-ocr" => {
            assert_eq!(r.path, "/v1/chat/completions");
            assert_eq!(r.headers["authorization"], format!("Bearer {KEY}"));
            let payload = json_image();
            assert_eq!(payload["model"], "vision-fixture");
            assert!(
                payload["messages"][0]["content"][1]["image_url"]["url"]
                    .as_str()
                    .unwrap()
                    .starts_with("data:image/png;base64,")
            );
        }
        "tencent-ocr" => {
            assert_eq!(r.headers["x-tc-action"], "GeneralAccurateOCR");
            assert_eq!(r.headers["x-tc-version"], "2018-11-19");
            assert_eq!(r.headers["x-tc-region"], "ap-beijing");
            let auth = &r.headers["authorization"];
            assert!(auth.starts_with(&format!("TC3-HMAC-SHA256 Credential={APP_ID}/")));
            assert!(auth.contains("/ocr/tc3_request"));
            assert!(json_image()["ImageBase64"].is_string());
        }
        "aliyun-ocr" => {
            assert_eq!(r.headers["x-acs-action"], "RecognizeGeneral");
            assert_eq!(r.headers["x-acs-version"], "2021-07-07");
            assert_eq!(r.headers["content-type"], "application/octet-stream");
            assert!(
                r.headers["authorization"]
                    .starts_with(&format!("ACS3-HMAC-SHA256 Credential={APP_ID},"))
            );
            assert_eq!(r.body, IMAGE);
        }
        "youdao-ocr" => {
            assert_eq!(r.path, "/ocrapi");
            let form = fields(&r.body);
            for (key, value) in [
                ("detectType", "10012"),
                ("imageType", "1"),
                ("langType", "auto"),
                ("docType", "json"),
                ("signType", "v3"),
                ("rotate", "donot_rotate"),
                ("appKey", APP_ID),
            ] {
                assert_eq!(form[key], value);
            }
            assert_eq!(
                form["sign"],
                youdao_v3_sign(
                    APP_ID,
                    &form["img"],
                    &form["salt"],
                    &form["curtime"],
                    SECRET
                )
            );
        }
        "google-vision-ocr" => {
            assert_eq!(r.path, "/v1/images:annotate");
            assert_eq!(r.headers["x-goog-api-key"], KEY);
            assert_eq!(
                json_image()["requests"][0]["features"][0]["type"],
                "TEXT_DETECTION"
            );
        }
        "ocr-space" => {
            assert_eq!(r.path, "/parse/image");
            assert_eq!(r.headers["apikey"], KEY);
            assert!(r.headers["content-type"].starts_with("multipart/form-data; boundary="));
            let data = String::from_utf8_lossy(&r.body);
            for field in [
                "name=\"isOverlayRequired\"\r\n\r\ntrue",
                "name=\"OCREngine\"\r\n\r\n2",
                "name=\"base64Image\"\r\n\r\ndata:image/png;base64,",
            ] {
                assert!(data.contains(field));
            }
        }
        _ => unreachable!(),
    }
}

fn vendor_error(provider: &str, credential: &str) -> Value {
    let message = format!("private vendor body {credential}");
    match provider {
        "cloud-vision-ocr" => json!({"error":{"message":message}}),
        "tencent-ocr" => json!({"Response":{"Error":{"Code":"AuthFailure","Message":message}}}),
        "aliyun-ocr" => json!({"Code":"InvalidAccessKeyId","Message":message}),
        "youdao-ocr" => json!({"errorCode":"202","message":message}),
        "google-vision-ocr" => {
            json!({"responses":[{"error":{"status":"PERMISSION_DENIED","message":message}}]})
        }
        "ocr-space" => json!({"IsErroredOnProcessing":true,"ErrorMessage":[message]}),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn coordinate_protocols_and_error_isolation() {
    for (provider, credentials) in [
        ("cloud-vision-ocr", KEY_FIELDS),
        ("tencent-ocr", PAIR),
        ("aliyun-ocr", PAIR),
        ("youdao-ocr", PAIR),
        ("google-vision-ocr", KEY_FIELDS),
        ("ocr-space", KEY_FIELDS),
    ] {
        let leaked = if credentials == PAIR { SECRET } else { KEY };
        let step = AtomicUsize::new(0);
        let mock = Mock::start(move |request| {
            verify_request(provider, &request);
            match step.fetch_add(1, Ordering::Relaxed) {
                0 => Reply::json(output(provider, TEXT)),
                1 => Reply::json(output(provider, leaked)),
                2 => Reply::json(vendor_error(provider, leaked)),
                _ => Reply::text(500, format!("private vendor body {leaked}")),
            }
        })
        .await;
        let engine = RemoteOcrEngines::new(mock.client(&[MOCK_HOST]));
        let asset = asset(provider);
        let secrets = credentials
            .iter()
            .map(|&(k, v)| (k.into(), v.into()))
            .collect();
        let context = context(&asset, &secrets);
        let lines = engine.recognize(&context).await.unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].bounds, OcrQuad::from_rect(10.0, 20.0, 30.0, 15.0));
        assert_eq!(lines[0].text, TEXT);
        for _ in 0..3 {
            let error = engine.recognize(&context).await.unwrap_err().to_string();
            assert!(!error.contains(leaked), "{provider}: {error}");
            assert!(!error.contains("private vendor body"));
        }
    }
}

#[tokio::test]
async fn vision_rejects_bad_configuration_before_sending_and_accepts_plain_text() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let engine = RemoteOcrEngines::new(Arc::new(
        bs_providers::TranslationHttpClient::new().unwrap(),
    ));
    let mut asset = asset("cloud-vision-ocr");
    asset.endpoint = Some(format!("http://{}", listener.local_addr().unwrap()));
    let keys = BTreeMap::from([("apiKey".into(), KEY.into())]);
    asset.remote_model_name = None;
    assert!(matches!(
        engine.recognize(&context(&asset, &keys)).await,
        Err(ProviderError::Validation(_))
    ));
    asset.remote_model_name = Some("vision".into());
    assert!(matches!(
        engine.recognize(&context(&asset, &BTreeMap::new())).await,
        Err(ProviderError::Unauthorized(_))
    ));
    let endpoint = asset.endpoint.replace("bad-address".into());
    assert!(matches!(
        engine.recognize(&context(&asset, &keys)).await,
        Err(ProviderError::Core(_))
    ));
    asset.endpoint = endpoint;
    assert!(
        tokio::time::timeout(Duration::from_millis(70), listener.accept())
            .await
            .is_err()
    );

    let mock =
        Mock::start(|_| Reply::json(json!({"choices":[{"message":{"content":"first\nsecond"}}]})))
            .await;
    asset.endpoint = Some(mock.url.clone());
    let lines = engine.recognize(&context(&asset, &keys)).await.unwrap();
    assert_eq!(
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(
        lines[1].bounds,
        OcrQuad {
            estimated: true,
            ..OcrQuad::from_rect(0.0, 32.0, 220.0, 32.0)
        }
    );
}

#[tokio::test]
async fn baidu_caches_token_refreshes_once_and_blocks_token_and_error_echoes() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let mock = Mock::start(move |request| {
        let (path, query) = request.path.split_once('?').unwrap();
        let query = fields(query);
        match count.fetch_add(1, Ordering::Relaxed) {
            step @ (0 | 2) => {
                assert_eq!(path, "/oauth/2.0/token");
                assert_eq!(query["client_id"], APP_ID);
                assert_eq!(query["client_secret"], SECRET);
                assert_eq!(query["grant_type"], "client_credentials");
                Reply::json(json!({"access_token":format!("token-{step}"),"expires_in":3600}))
            }
            step => {
                assert_eq!(path, "/rest/2.0/ocr/v1/accurate");
                assert_eq!(
                    query["access_token"],
                    if step == 1 { "token-0" } else { "token-2" }
                );
                assert!(fields(request.body).contains_key("image"));
                match step {
                    1 => {
                        Reply::json(json!({"error_code":110,"error_msg":"expired private detail"}))
                    }
                    3 | 4 => Reply::json(output("baidu-ocr", TEXT)),
                    5 => Reply::json(output("baidu-ocr", "token-2")),
                    6 => Reply::json(output("baidu-ocr", SECRET)),
                    _ => Reply::json(json!({"error_code":999,"error_msg":"private vendor body"})),
                }
            }
        }
    })
    .await;
    let engine = RemoteOcrEngines::new(mock.client(&[MOCK_HOST]));
    let asset = asset("baidu-ocr");
    let keys = PAIR.iter().map(|&(k, v)| (k.into(), v.into())).collect();
    let context = context(&asset, &keys);
    for _ in 0..2 {
        let lines = engine.recognize(&context).await.unwrap();
        assert_eq!(lines[0].bounds, OcrQuad::from_rect(10.0, 20.0, 30.0, 15.0));
    }
    for private in ["token-2", SECRET, "private vendor body"] {
        assert!(
            !engine
                .recognize(&context)
                .await
                .unwrap_err()
                .to_string()
                .contains(private)
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), 8);
}

#[tokio::test]
async fn google_document_breaks_aggregate_normalized_bounds_per_line() {
    let glyph = |text: &str, x: f64, y: f64| {
        json!({"text":text,
        "property":{"detectedBreak":{"type":"LINE_BREAK"}},
        "boundingBox":{"normalizedVertices":[{"x":x,"y":y},{"x":x+0.1,"y":y},
            {"x":x+0.1,"y":y+0.1},{"x":x,"y":y+0.1}]}})
    };
    let symbols = vec![glyph("A", 0.0, 0.0), glyph("B", 0.0, 0.5)];
    let mock = Mock::start(move |_| {
        Reply::json(json!({"responses":[{"fullTextAnnotation":{"pages":[
            {"blocks":[{"paragraphs":[{"words":[{"symbols":symbols}]}]}]}
        ]}}]}))
    })
    .await;
    let engine = RemoteOcrEngines::new(mock.client(&[MOCK_HOST]));
    let keys = BTreeMap::from([("apiKey".into(), KEY.into())]);
    let lines = engine
        .recognize(&context(&asset("google-vision-ocr"), &keys))
        .await
        .unwrap();
    assert_eq!(
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["A", "B"]
    );
    assert_eq!(lines[1].bounds.points[0].y, 32.0);
    assert_eq!(lines[0].bounds.points[1].x, 22.0);
}
