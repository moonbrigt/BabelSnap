#[path = "cases/cloud.rs"]
mod cloud;
#[path = "cases/free.rs"]
mod free;
#[path = "cases/hymt.rs"]
mod hymt;
#[path = "cases/ocr.rs"]
mod ocr;
#[path = "cases/quality.rs"]
mod quality;
#[path = "cases/security.rs"]
mod security;
mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use bs_core::{ModelKind, ModelPoolCatalog, ProviderRegistry};
use bs_providers::{LocalLlamaRuntime, TranslationHttpClient, TranslationRouter};
use serde_json::Value;
use tokio::{net::TcpListener, task::JoinHandle};

use support::{Request, TestEnvironment, read_request, write_response};

const KEY: &str = "fixture-api-key";
const APP_ID: &str = "fixture-app-id";
const SECRET: &str = "fixture-app-secret";
const MOCK_HOST: &str = "https://provider.test";
const KEY_FIELDS: &[(&str, &str)] = &[("apiKey", KEY)];
const PAIR: &[(&str, &str)] = &[("appId", APP_ID), ("apiSecret", SECRET)];

struct Reply {
    status: u16,
    headers: &'static str,
    body: String,
}

impl Reply {
    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: "",
            body: body.into(),
        }
    }

    fn json(value: Value) -> Self {
        Self {
            status: 200,
            headers: "Content-Type: application/json\r\n",
            body: value.to_string(),
        }
    }

    fn redirect(location: &'static str) -> Self {
        Self {
            status: 302,
            headers: location,
            body: String::new(),
        }
    }
}

struct Mock {
    url: String,
    task: JoinHandle<()>,
}

impl Mock {
    async fn start(handler: impl Fn(Request) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let reply = handler(request);
                write_response(
                    &mut socket,
                    reply.status,
                    reply.headers,
                    reply.body.as_bytes(),
                )
                .await;
            }
        });
        Self { task, url }
    }

    fn client(&self, upstreams: &[&str]) -> Arc<TranslationHttpClient> {
        let mut http = TranslationHttpClient::new().unwrap();
        for upstream in upstreams {
            http = http.with_origin_override(upstream, &self.url).unwrap();
        }
        Arc::new(http)
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn router(env: &TestEnvironment, http: Arc<TranslationHttpClient>) -> TranslationRouter {
    let runtime = LocalLlamaRuntime::new(
        &env.paths.data_root,
        http.clone(),
        &env.store.general().unwrap(),
    );
    TranslationRouter::new(
        env.store.clone(),
        env.secrets.clone(),
        http,
        Arc::new(runtime),
    )
}

fn fields(encoded: impl AsRef<[u8]>) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(encoded.as_ref())
        .into_owned()
        .collect()
}

fn body(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

#[test]
fn translation_catalog_registry_and_router_are_aligned() {
    let env = TestEnvironment::new(false);
    let router = router(&env, Arc::new(TranslationHttpClient::new().unwrap()));
    let translation_entries: Vec<_> = ProviderRegistry::all()
        .iter()
        .filter(|entry| entry.kind == ModelKind::Translation)
        .map(|entry| entry.key)
        .collect();
    assert_eq!(translation_entries.len(), 20);
    let registry: BTreeSet<_> = translation_entries.into_iter().collect();
    assert_eq!(registry.len(), 20);
    assert_eq!(registry, router.registered_providers());
    let catalog = ModelPoolCatalog::default_assets();
    let keys = catalog
        .iter()
        .filter(|asset| asset.kind == ModelKind::Translation)
        .map(|asset| asset.provider_key.as_str())
        .collect();
    assert_eq!(registry, keys);
}

#[test]
fn opening_a_legacy_pool_adds_large_models_without_changing_imports_or_bindings() {
    let env = TestEnvironment::new(false);
    env.configure(
        "anthropic",
        |asset| asset.remote_model_name = Some("legacy-cloud-id".into()),
        KEY_FIELDS,
    );
    let path = env.paths.data_root.join("user.gguf");
    std::fs::write(&path, b"GGUF").unwrap();
    let imported = bs_providers::ModelDownloadService::new(&env.paths, env.store.clone())
        .import_local_gguf(&path, "Imported")
        .unwrap();
    env.store
        .update_pool(|pool| {
            let mut binding = pool.bindings()[&bs_core::ModuleId::IoTranslate].clone();
            binding.translation_model_id = Some(imported.id.clone());
            pool.bind_module(binding)
        })
        .unwrap();
    let original = env.store.pool().unwrap();
    let file = env.paths.settings_dir.join("model-pool.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let large = [
        "local-hymt-7b",
        "local-qwen3-8b",
        "local-gemma2-9b",
        "local-translategemma-12b",
    ];
    let assets = saved["assets"].as_array_mut().unwrap();
    assets.retain(|asset| !large.contains(&asset["id"].as_str().unwrap()));
    assert_eq!(assets.len() + 4, original.assets().len());
    std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
    let reopened = bs_storage::JsonSettingsStore::open(&env.paths)
        .unwrap()
        .pool()
        .unwrap();
    assert_eq!(reopened.bindings(), original.bindings());
    assert_eq!(reopened.asset(&imported.id).unwrap(), &imported);
    assert_eq!(reopened, original);
}

#[tokio::test]
async fn saved_chat_paths_are_shared_by_translation_and_discovery() {
    for (provider, base, post, get) in [
        (
            "anthropic",
            "/tenant/messages",
            "/tenant/messages/messages",
            "/tenant/messages/models",
        ),
        (
            "openai-compatible",
            "/tenant/chat/completions",
            "/tenant/chat/completions/chat/completions",
            "/tenant/chat/completions/models",
        ),
        (
            "anthropic",
            "/messages",
            "/messages/messages",
            "/messages/models",
        ),
        (
            "anthropic",
            "/chat/completions",
            "/chat/completions/messages",
            "/chat/completions/models",
        ),
        (
            "openai-compatible",
            "/messages",
            "/messages/chat/completions",
            "/messages/models",
        ),
        (
            "openai-compatible",
            "/chat/completions",
            "/chat/completions/chat/completions",
            "/chat/completions/models",
        ),
        ("anthropic", "", "/messages", "/models"),
        ("openai-compatible", "", "/chat/completions", "/models"),
    ] {
        let anthropic = provider == "anthropic";
        let mock = Mock::start(move |request| {
            if anthropic {
                assert!(request.headers["x-api-key"] == KEY);
            } else {
                assert!(request.headers["authorization"] == format!("Bearer {KEY}"));
            }
            if request.method == "GET" {
                assert_eq!(request.path, get);
                return Reply::json(serde_json::json!({"data":[{"id":"test-model"}]}));
            }
            assert_eq!(request.path, post);
            Reply::json(if anthropic {
                serde_json::json!({"content":[{"type":"text","text":"你好"}]})
            } else {
                serde_json::json!({"choices":[{"message":{"content":"你好"}}]})
            })
        })
        .await;
        let env = TestEnvironment::new(false);
        let endpoint = if base.is_empty() {
            let protocol = ProviderRegistry::get(provider)
                .unwrap()
                .chat_protocol
                .unwrap();
            bs_providers::http::chat_endpoint(&format!("{MOCK_HOST}{post}"), false, protocol)
                .unwrap()
        } else {
            format!("{MOCK_HOST}{base}")
        };
        env.configure(
            provider,
            |asset| {
                asset.endpoint = Some(endpoint.clone());
                asset.remote_model_name = Some("test-model".into());
            },
            KEY_FIELDS,
        );
        let client = mock.client(&[MOCK_HOST]);
        let answer = router(&env, client.clone())
            .translate(&support::translation(provider, "Hello", "en", "zh-Hans"))
            .await
            .unwrap();
        assert_eq!(answer.translated_text, "你好");
        let discovery = bs_providers::ModelDiscoveryService::new(client);
        let models = discovery
            .fetch_remote_models(&endpoint, Some(KEY), false, anthropic)
            .await;
        assert_eq!(models.models, ["test-model"]);
    }
}
