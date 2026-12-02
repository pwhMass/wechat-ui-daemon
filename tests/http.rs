// SPDX-License-Identifier: MIT

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use tower::ServiceExt;
use wechat_ui_daemon::{
    http,
    ui::{UiConfig, UiService},
};

#[tokio::test]
async fn invalid_queries_are_structured_errors_before_accessing_ui() {
    let app = http::router(UiService::start(UiConfig::default()));
    for query in ["limit=0", "limit=101", "limit=-1", "limit=no", "other=1"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/messages/current?{query}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "invalid_limit");
    }
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn unsupported_platform_does_not_report_empty_ui_success() {
    let app = http::router(UiService::start(UiConfig::default()));
    for path in ["/v1/wechat/ui-tree", "/v1/messages/current"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "unsupported_platform");
    }
}
