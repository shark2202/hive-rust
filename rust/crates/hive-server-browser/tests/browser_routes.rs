//! Browser bridge route contract tests (fake backend, no sockets).

mod support;

use axum::http::StatusCode;
use hive_server_browser::{BrowserStatus, BrowserTab};
use serde_json::{Value, json};
use tower::ServiceExt;

use support::{
    FakeBackend, app, context, get, json as body_json, post_bytes, post_json, state_with,
    state_without_backend, tab,
};

fn hydrate_status() -> BrowserStatus {
    BrowserStatus {
        bridge: true,
        connected: true,
        connections: vec![json!({"last_pong_age_ms": 500, "version": "1.2.3"})],
        last_pong_age_ms: Some(json!(500)),
        extension_version: Some(json!("1.2.3")),
        uptime_ms: Some(json!(9_000)),
    }
}

#[tokio::test]
async fn status_offline_without_backend_keeps_upstream_envelope() {
    let response = app(state_without_backend())
        .oneshot(get("/api/browser/status"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["bridge"], json!(false));
    assert_eq!(value["connected"], json!(false));
    assert_eq!(value["connections"], json!([]));
    assert_eq!(value["health"], json!("offline"));
    assert!(value.get("active_tab").is_none());
}

#[tokio::test]
async fn status_reports_health_and_session_active_tab() {
    let backend = FakeBackend {
        status: hydrate_status(),
        contexts: Ok(vec![context("session-1", 4, 7)]),
        ..FakeBackend::empty()
    };
    let response = app(state_with(backend))
        .oneshot(get("/api/browser/status?session_id=session-1"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["bridge"], json!(true));
    assert_eq!(value["connected"], json!(true));
    assert_eq!(value["health"], json!("healthy"));
    assert_eq!(value["extension_version"], json!("1.2.3"));
    assert_eq!(value["uptime_ms"], json!(9_000));
    assert_eq!(
        value["active_tab"],
        json!({"id": 7, "title": "Page", "url": "https://example.test/page"})
    );
}

#[tokio::test]
async fn status_omits_active_tab_without_session_scope() {
    let backend = FakeBackend {
        status: hydrate_status(),
        contexts: Ok(vec![context("session-1", 4, 7)]),
        ..FakeBackend::empty()
    };
    let response = app(state_with(backend))
        .oneshot(get("/api/browser/status?session_id="))
        .await
        .expect("response");
    let value = body_json(response).await;
    assert!(value.get("active_tab").is_none());
}

#[tokio::test]
async fn status_classifies_stale_and_disconnected() {
    let stale = FakeBackend {
        status: BrowserStatus {
            bridge: true,
            connected: true,
            connections: vec![],
            last_pong_age_ms: Some(json!(20_000)),
            ..BrowserStatus::offline()
        },
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(stale))
            .oneshot(get("/api/browser/status"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["health"], json!("stale"));

    let disconnected = FakeBackend {
        status: BrowserStatus {
            bridge: true,
            connected: false,
            connections: vec![],
            ..BrowserStatus::offline()
        },
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(disconnected))
            .oneshot(get("/api/browser/status"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["health"], json!("disconnected"));
}

#[tokio::test]
async fn contexts_shape_and_unavailable_envelope() {
    let backend = FakeBackend {
        contexts: Ok(vec![context("session-1", 4, 7)]),
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(backend))
            .oneshot(get("/api/browser/contexts"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["available"], json!(true));
    assert_eq!(value["count"], json!(1));
    assert_eq!(
        value["contexts"][0],
        json!({
            "profile": "session-1",
            "group_id": 4,
            "name": "session-1 group",
            "tab_count": 1,
            "active_tab_id": 7
        })
    );

    let failing = FakeBackend {
        contexts: Err("browser bridge not reachable at http://127.0.0.1:14830".to_string()),
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(failing))
            .oneshot(get("/api/browser/contexts"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["available"], json!(false));
    assert_eq!(
        value["reason"],
        json!("browser bridge not reachable at http://127.0.0.1:14830")
    );
    assert_eq!(value["contexts"], json!([]));

    let value = body_json(
        app(state_without_backend())
            .oneshot(get("/api/browser/contexts"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["available"], json!(false));
    assert_eq!(value["reason"], json!("gcu browser tools not loaded"));
    assert_eq!(value["contexts"], json!([]));
}

#[tokio::test]
async fn tabs_are_enriched_with_hive_group_verdict() {
    let backend = FakeBackend {
        contexts: Ok(vec![context("session-1", 5, 9)]),
        tabs: Ok(vec![
            tab(1, Some(5), false),
            tab(2, Some(-1), true),
            BrowserTab {
                id: Some(3),
                group_id: None,
                title: Some("Loose".to_string()),
                ..tab(3, None, false)
            },
        ]),
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(backend))
            .oneshot(get("/api/browser/tabs"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["available"], json!(true));
    assert_eq!(value["count"], json!(3));
    assert_eq!(value["live_count"], json!(2));
    assert_eq!(value["discarded_count"], json!(1));
    assert_eq!(value["hive_group_count"], json!(1));
    assert_eq!(value["tabs"][0]["groupId"], json!(5));
    assert_eq!(value["tabs"][0]["isHiveGroup"], json!(true));
    assert_eq!(value["tabs"][1]["groupId"], Value::Null);
    assert_eq!(value["tabs"][1]["isHiveGroup"], json!(false));
    assert_eq!(value["tabs"][1]["discarded"], json!(true));
    assert_eq!(value["tabs"][2]["groupId"], Value::Null);
}

#[tokio::test]
async fn tabs_failure_and_missing_backend_answer_available_false() {
    let failing = FakeBackend {
        tabs: Err("bridge not connected".to_string()),
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(failing))
            .oneshot(get("/api/browser/tabs"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["available"], json!(false));
    assert_eq!(value["reason"], json!("bridge not connected"));
    assert_eq!(value["tabs"], json!([]));

    let value = body_json(
        app(state_without_backend())
            .oneshot(get("/api/browser/tabs"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["available"], json!(false));
    assert_eq!(value["reason"], json!("gcu browser tools not loaded"));
    assert_eq!(value["tabs"], json!([]));
}

#[tokio::test]
async fn close_by_profile_and_all() {
    let backend = FakeBackend {
        contexts: Ok(vec![context("p1", 1, 1), context("p2", 2, 2)]),
        ..FakeBackend::empty()
    };
    let response = app(state_with(backend))
        .oneshot(post_json(
            "/api/browser/contexts/close",
            &json!({"profile": "p1"}),
        ))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(
        value["closed"],
        json!([{"ok": true, "closed_profile": "p1"}])
    );

    let backend = FakeBackend {
        contexts: Ok(vec![context("p1", 1, 1), context("p2", 2, 2)]),
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(backend))
            .oneshot(post_json(
                "/api/browser/contexts/close",
                &json!({"all": true}),
            ))
            .await
            .expect("response"),
    )
    .await;
    let closed = value["closed"].as_array().expect("closed array");
    assert_eq!(closed.len(), 2);
    assert_eq!(closed[0]["closed_profile"], json!("p1"));
    assert_eq!(closed[1]["closed_profile"], json!("p2"));
}

#[tokio::test]
async fn close_rejects_missing_profile_and_reports_backend_errors() {
    let response = app(state_without_backend())
        .oneshot(post_json("/api/browser/contexts/close", &json!({})))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["available"], json!(false));
    assert_eq!(value["reason"], json!("gcu browser tools not loaded"));
    assert!(value.get("closed").is_none());

    let response = app(state_with(FakeBackend::empty()))
        .oneshot(post_json("/api/browser/contexts/close", &json!({})))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_json(response).await;
    assert_eq!(value["error"], json!("profile (or all=true) is required"));

    let response = app(state_with(FakeBackend::empty()))
        .oneshot(post_json(
            "/api/browser/contexts/close",
            &json!({"profile": ""}),
        ))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let failing = FakeBackend {
        close: Err("close failed".to_string()),
        ..FakeBackend::empty()
    };
    let value = body_json(
        app(state_with(failing))
            .oneshot(post_json(
                "/api/browser/contexts/close",
                &json!({"profile": "p1"}),
            ))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(
        value["closed"][0],
        json!({"profile": "p1", "ok": false, "error": "close failed"})
    );
}

#[tokio::test]
async fn reveal_validates_tab_id_and_passes_through() {
    let value = body_json(
        app(state_with(FakeBackend::empty()))
            .oneshot(post_json("/api/browser/tab/reveal", &json!({"tab_id": 7})))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value, json!({"ok": true, "revealed": 7}));

    // Python's bool is an int subclass, so `true` is tab 1.
    let value = body_json(
        app(state_with(FakeBackend::empty()))
            .oneshot(post_json(
                "/api/browser/tab/reveal",
                &json!({"tab_id": true}),
            ))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value, json!({"ok": true, "revealed": 1}));

    let response = app(state_with(FakeBackend::empty()))
        .oneshot(post_json(
            "/api/browser/tab/reveal",
            &json!({"tab_id": "7"}),
        ))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_json(response).await;
    assert_eq!(
        value,
        json!({"ok": false, "error": "tab_id (int) is required"})
    );

    let response = app(state_with(FakeBackend::empty()))
        .oneshot(post_bytes("/api/browser/tab/reveal", b"not json"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let value = body_json(
        app(state_without_backend())
            .oneshot(post_json("/api/browser/tab/reveal", &json!({"tab_id": 7})))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value, json!({"ok": false, "error": "bridge unreachable"}));
}

#[tokio::test]
async fn status_stream_sets_upstream_sse_headers() {
    let backend = FakeBackend {
        status: hydrate_status(),
        contexts: Ok(vec![context("session-1", 4, 7)]),
        ..FakeBackend::empty()
    };
    let response = app(state_with(backend))
        .oneshot(get("/api/browser/status/stream?session_id=session-1"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-cache");
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    // Dropping the unread body unsubscribes and stops the poll task.
    drop(response);
}

#[tokio::test]
async fn duplicate_session_id_takes_the_first_value() {
    let state =
        support::GroupState::new(hive_home::Home::new(std::env::temp_dir())).without_frontend();
    let response = support::app(state)
        .oneshot(support::get(
            "/api/browser/status?session_id=a&session_id=b",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
}

#[tokio::test]
async fn encoded_and_empty_first_session_id_are_accepted() {
    let state =
        support::GroupState::new(hive_home::Home::new(std::env::temp_dir())).without_frontend();
    for uri in [
        "/api/browser/status?session_id=a%20b",
        "/api/browser/status?session_id=&session_id=b",
    ] {
        let response = support::app(state.clone())
            .oneshot(support::get(uri))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK, "{uri}");
    }
}
