// SPDX-License-Identifier: MIT
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;
use wechat_ui_daemon::{
    http,
    ui::{UiConfig, UiService},
};

#[tokio::test]
async fn every_response_has_a_fresh_internal_id_even_for_invalid_input() {
    let app = http::router(UiService::start(UiConfig::default()));
    let mut ids = Vec::new();
    for path in ["/health", "/v1/messages/current?limit=0", "/not-found"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("x-request-id", "caller-must-not-choose-internal-id")
                    .header("x-bench-run-id", "invalid/run")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let id = response.headers()["x-request-id"]
            .to_str()
            .unwrap()
            .to_owned();
        assert_ne!(id, "caller-must-not-choose-internal-id");
        assert!(!ids.contains(&id));
        ids.push(id);
    }
}

#[tokio::test]
async fn diagnostic_router_has_no_write_or_login_actions() {
    let app = http::readonly_router(UiService::start(UiConfig::default()));
    for path in [
        "/v1/messages/draft",
        "/v1/messages/send",
        "/v1/wechat/login/start",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().contains_key("x-request-id"));
    }
}

#[tokio::test]
async fn draft_diagnostic_router_allows_only_the_draft_write_endpoint() {
    let app = http::draft_diagnostic_router(UiService::start(UiConfig::default()));
    for (path, expected) in [
        ("/v1/messages/draft", StatusCode::BAD_REQUEST),
        ("/v1/messages/send", StatusCode::NOT_FOUND),
        ("/v1/wechat/login/start", StatusCode::NOT_FOUND),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}
