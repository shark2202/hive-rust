//! Shared fixtures for the browser/discover/root integration tests.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use hive_home::Home;
pub use hive_server_browser::GroupState;
use hive_server_browser::{BrowserBackend, BrowserContext, BrowserStatus, BrowserTab};
use serde_json::{Value, json};

/// A browser backend with scripted success/failure for every method.
pub struct FakeBackend {
    pub status: BrowserStatus,
    pub contexts: Result<Vec<BrowserContext>, String>,
    pub tabs: Result<Vec<BrowserTab>, String>,
    pub close: Result<(), String>,
}

impl FakeBackend {
    pub fn empty() -> Self {
        Self {
            status: BrowserStatus::offline(),
            contexts: Ok(Vec::new()),
            tabs: Ok(Vec::new()),
            close: Ok(()),
        }
    }
}

#[async_trait]
impl BrowserBackend for FakeBackend {
    async fn status(&self) -> BrowserStatus {
        self.status.clone()
    }

    async fn contexts(&self) -> Result<Vec<BrowserContext>, String> {
        self.contexts.clone()
    }

    async fn tabs(&self) -> Result<Vec<BrowserTab>, String> {
        self.tabs.clone()
    }

    async fn reveal(&self, tab_id: i64) -> Value {
        json!({"ok": true, "revealed": tab_id})
    }

    async fn close_profile(&self, profile: &str) -> Result<Value, String> {
        match &self.close {
            Ok(()) => Ok(json!({"ok": true, "closed_profile": profile})),
            Err(error) => Err(error.clone()),
        }
    }
}

pub fn test_home() -> Home {
    Home::new(std::env::temp_dir().join("hive-server-browser-tests"))
}

pub fn state_with(backend: FakeBackend) -> GroupState {
    state_with_arc(Arc::new(backend))
}

pub fn state_with_arc(backend: Arc<dyn BrowserBackend>) -> GroupState {
    GroupState::new(test_home())
        .without_frontend()
        .with_browser(backend)
        .with_poll_interval(Duration::from_secs(3600))
}

pub fn state_without_backend() -> GroupState {
    GroupState::new(test_home()).without_frontend()
}

pub fn app(state: GroupState) -> Router {
    hive_server_browser::root_router().with_state(state)
}

pub fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("request")
}

pub fn post_json(uri: &str, value: &Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(value.to_string()))
        .expect("request")
}

pub fn post_bytes(uri: &str, bytes: &'static [u8]) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(bytes))
        .expect("request")
}

pub async fn json(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

pub fn tab(id: i64, group_id: Option<i64>, discarded: bool) -> BrowserTab {
    BrowserTab {
        id: Some(id),
        window_id: Some(2),
        group_id,
        url: Some(format!("https://example.test/{id}")),
        title: Some(format!("Tab {id}")),
        discarded,
        active: false,
        audible: false,
        pinned: false,
    }
}

pub fn context(profile: &str, group_id: i64, tab_id: i64) -> BrowserContext {
    BrowserContext {
        profile: Some(profile.to_string()),
        group_id: Some(group_id),
        name: Some(format!("{profile} group")),
        tabs: vec![BrowserTab {
            id: Some(tab_id),
            window_id: Some(2),
            group_id: Some(group_id),
            url: Some("https://example.test/page".to_string()),
            title: Some("Page".to_string()),
            discarded: false,
            active: false,
            audible: false,
            pinned: false,
        }],
        active_tab_id: Some(tab_id),
    }
}

pub fn loaded(path: PathBuf) -> Vec<PathBuf> {
    vec![path]
}
