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
