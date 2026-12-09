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
async fn diagnostic_invalid_queries_are_structured_errors_before_accessing_ui() {
    let app = http::readonly_router(UiService::start(UiConfig::default()));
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
    for path in ["/v1/wechat/login/status", "/v1/wechat/login/qr"] {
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

#[tokio::test]
async fn invalid_login_commands_are_rejected_before_accessing_ui() {
    let app = http::router(UiService::start(UiConfig::default()));
    for body in [
        r#"{"method":"send"}"#,
        r#"{"method":"auto","pid":1}"#,
        r#"{"method":7}"#,
        "not-json",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/wechat/login/start")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "invalid_login_request");
    }
}

#[tokio::test]
async fn diagnostic_invalid_drafts_are_rejected_before_accessing_ui() {
    let app = http::draft_diagnostic_router(UiService::start(UiConfig::default()));
    let mut bodies = vec![
        "not-json".to_owned(),
        r#"{}"#.into(),
        r#"{"target":{"kind":"file_transfer"}}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"text":""}"#.into(),
        r#"{"target":{"kind":"name","name":"  "},"text":"草稿"}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"text":7}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"text":"草稿","send":true}"#.into(),
        r#"{"target":{"kind":"file_transfer","extra":1},"text":"草稿"}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"text":"\u0000"}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"text":"\r"}"#.into(),
    ];
    bodies.push(
        serde_json::json!({"target":{"kind":"file_transfer"},"text":"字".repeat(2001)}).to_string(),
    );
    for body in bodies {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/messages/draft")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "invalid_draft_request");
    }
}

#[tokio::test]
async fn invalid_sends_are_rejected_before_accessing_ui() {
    let app = http::router(UiService::start(UiConfig::default()));
    for body in [
        "not-json",
        r#"{}"#,
        r#"{"target":{"kind":"file_transfer"},"text":" \n\t"}"#,
        r#"{"target":{"kind":"file_transfer"},"text":"正文","repeat":2}"#,
        r#"{"target":{"kind":"file_transfer"},"text":"\r"}"#,
        r#"{"target":{"kind":"name","name":""},"text":"正文"}"#,
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/messages/send")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "invalid_send_request");
    }
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn valid_send_requires_linux_ui() {
    let app = http::router(UiService::start(UiConfig::default()));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages/send")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"target":{"kind":"file_transfer"},"text":"示例文字"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn diagnostic_valid_draft_requires_linux_ui() {
    let app = http::draft_diagnostic_router(UiService::start(UiConfig::default()));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages/draft")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"target":{"kind":"file_transfer"},"text":"中文\n🙂"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn invalid_target_reads_are_rejected_before_accessing_ui() {
    let app = http::router(UiService::start(UiConfig::default()));
    let mut invalid = vec![
        "not-json".to_owned(),
        r#"{}"#.into(),
        r#"{"target":{"kind":"search","name":"示例"}}"#.into(),
        r#"{"target":{"kind":"name"}}"#.into(),
        r#"{"target":{"kind":"name","name":"  "}}"#.into(),
        r#"{"target":{"kind":"name","name":"示例","chat_type":"friend"}}"#.into(),
        r#"{"target":{"kind":"name","name":"示例","chat_type":1}}"#.into(),
        r#"{"target":{"kind":"file_transfer","chat_type":"contact"}}"#.into(),
        r#"{"target":{"kind":"name","name":"示例\n会话"}}"#.into(),
        r#"{"target":{"kind":"file_transfer","name":"示例"}}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"extra":1}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"limit":null}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"limit":-1}"#.into(),
        r#"{"target":{"kind":"file_transfer"},"limit":"20"}"#.into(),
    ];
    invalid.push(serde_json::json!({"target":{"kind":"name","name":"名".repeat(257)}}).to_string());
    for (body, code) in invalid
        .into_iter()
        .map(|body| (body, "invalid_read_request"))
        .chain([0, 101].map(|limit| {
            (
                serde_json::json!({"target":{"kind":"file_transfer"},"limit":limit}).to_string(),
                "invalid_limit",
            )
        }))
    {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/messages/read")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], code);
    }
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn valid_target_read_with_default_limit_dispatches_to_ui() {
    let app = http::router(UiService::start(UiConfig::default()));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages/read")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"target":{"kind":"file_transfer"}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn typed_names_are_accepted_for_read_and_send() {
    let app = http::router(UiService::start(UiConfig::default()));
    for chat_type in ["contact", "group"] {
        for operation in ["read", "send"] {
            let mut body = serde_json::json!({"target":{"kind":"name","name":"同名目标","chat_type":chat_type}});
            if operation != "read" {
                body["text"] = "合成内容".into();
            }
            let response = app
                .clone()
                .oneshot(
                    Request::post(format!("/v1/messages/{operation}"))
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NOT_IMPLEMENTED,
                "{operation} {chat_type}"
            );
        }
    }
}

#[tokio::test]
async fn login_session_changed_is_a_structured_conflict() {
    use axum::response::IntoResponse;
    let response = wechat_ui_daemon::error::ReadError::LoginSessionChanged.into_response();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "login_session_changed");
}

#[tokio::test]
async fn production_router_only_exposes_business_operations_and_login() {
    let app = http::router(UiService::start(UiConfig::default()));
    for (method, path) in [
        ("GET", "/v1/wechat/ui-tree"),
        ("GET", "/v1/messages/current"),
        ("POST", "/v1/messages/draft"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
