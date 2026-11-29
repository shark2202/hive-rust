//! `GET /` dashboard-entry tests: external dist or upstream's plain 404.

mod support;

use std::fs;

use axum::body::to_bytes;
use hive_home::Home;
use tower::ServiceExt;

use support::{app, get};

fn dist_with_index(index: &str) -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    fs::write(temp.path().join("index.html"), index).expect("index");
    temp
}

#[tokio::test]
async fn root_serves_dashboard_index() {
    let dist = dist_with_index("<html>dashboard</html>");
    let state =
        support::GroupState::new(Home::new(dist.path().join("home"))).with_frontend(dist.path());
    let response = app(state).oneshot(get("/")).await.expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .expect("content type")
            .starts_with("text/html")
    );
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"<html>dashboard</html>");
}

#[tokio::test]
async fn root_without_dist_is_upstream_404() {
    let temp = tempfile::tempdir().expect("tempdir");
    let state = support::GroupState::new(Home::new(temp.path())).without_frontend();
    let response = app(state).oneshot(get("/")).await.expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"404: Not Found");
}

#[tokio::test]
async fn frontend_dir_without_index_is_treated_as_no_dist() {
    let temp = tempfile::tempdir().expect("tempdir");
    fs::write(temp.path().join("app.js"), "console.log(1)").expect("asset");
    let state =
        support::GroupState::new(Home::new(temp.path().join("home"))).with_frontend(temp.path());
    let response = app(state).oneshot(get("/")).await.expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn head_root_serves_empty_body() {
    let dist = dist_with_index("index-body");
    let state =
        support::GroupState::new(Home::new(dist.path().join("home"))).with_frontend(dist.path());
    let request = axum::http::Request::builder()
        .method("HEAD")
        .uri("/")
        .body(axum::body::Body::empty())
        .expect("request");
    let response = app(state).oneshot(request).await.expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn spa_catch_all_serves_assets_and_falls_back_to_index() {
    let dist = dist_with_index("INDEX");
    fs::create_dir_all(dist.path().join("assets")).expect("assets dir");
    fs::write(dist.path().join("assets").join("app.js"), "console.log(1)").expect("asset");
    let state =
        support::GroupState::new(Home::new(dist.path().join("home"))).with_frontend(dist.path());

    let response = app(state.clone())
        .oneshot(get("/assets/app.js"))
        .await
        .expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .expect("content type")
            .starts_with("text/javascript")
    );
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"console.log(1)");

    let response = app(state)
        .oneshot(get("/some/client/route"))
        .await
        .expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"INDEX");
}

#[tokio::test]
async fn spa_catch_all_rejects_traversal() {
    let outer = tempfile::tempdir().expect("outer");
    let dist = outer.path().join("dist");
    fs::create_dir_all(&dist).expect("dist dir");
    fs::write(dist.join("index.html"), "INDEX").expect("index");
    fs::write(outer.path().join("secret.txt"), "SECRET").expect("secret");
    let state = support::GroupState::new(Home::new(outer.path().join("home"))).with_frontend(&dist);

    // A file that canonicalises outside the dist root is not served; the SPA
    // fallback answers index.html instead.
    let response = app(state)
        .oneshot(get("/../secret.txt"))
        .await
        .expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"INDEX");
}

#[tokio::test]
async fn spa_catch_all_without_dist_is_upstream_404() {
    let temp = tempfile::tempdir().expect("tempdir");
    let state = support::GroupState::new(Home::new(temp.path())).without_frontend();
    let response = app(state)
        .oneshot(get("/assets/app.js"))
        .await
        .expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"404: Not Found");
}
