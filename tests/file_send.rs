// SPDX-License-Identifier: MIT
use axum::{
    body::{Body, Bytes},
    http::{Request, StatusCode},
};
use futures_lite::stream;
use http_body_util::BodyExt;
use tower::ServiceExt;
use wechat_ui_daemon::{
    error::ReadError,
    file_send::{FileRequest, MAX_FILE_BYTES},
    http,
    ui::{UiConfig, UiService},
    wechat::ConversationTarget,
};

fn chunks(count: usize) -> Body {
    let chunk = Bytes::from(vec![0xa5; 1024 * 1024]);
    Body::from_stream(stream::iter(
        (0..count).map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
    ))
}

#[tokio::test]
async fn streamed_upload_accepts_exact_limit_and_rejects_overflow_and_disconnect() {
    assert!(
        FileRequest::from_upload(
            ConversationTarget::FileTransfer {},
            "boundary.bin".into(),
            chunks(100)
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        FileRequest::from_upload(
            ConversationTarget::FileTransfer {},
            "over.bin".into(),
            chunks(101)
        )
        .await,
        Err(ReadError::FileTooLarge)
    ));
    let broken = Body::from_stream(stream::iter([
        Ok(Bytes::from_static(b"partial")),
        Err(std::io::Error::other("synthetic disconnect")),
    ]));
    assert!(matches!(
        FileRequest::from_upload(
            ConversationTarget::FileTransfer {},
            "partial.bin".into(),
            broken
        )
        .await,
        Err(ReadError::InvalidFile)
    ));
    assert_eq!(MAX_FILE_BYTES, 104_857_600);
}

#[tokio::test]
async fn invalid_uploads_never_reach_ui_and_chunked_limit_is_enforced() {
    let ui = UiService::start(UiConfig::default());
    let app = http::router(ui.clone());
    for query in [
        "kind=invalid&filename=a.txt",
        "kind=file_transfer",
        "kind=file_transfer&filename=..",
        "kind=file_transfer&filename=a%2Fb",
        "kind=file_transfer&filename=a&other=1",
        "kind=name&name=&filename=a",
        "kind=name&name=example&chat_type=friend&filename=a.txt",
        "kind=file_transfer&chat_type=contact&filename=a.txt",
        "kind=file_transfer&name=unexpected&filename=a",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/v1/messages/send-file?{query}"))
                    .body(Body::from("synthetic"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let response = app
        .clone()
        .oneshot(
            Request::post("/v1/messages/send-file?kind=file_transfer&filename=over.bin")
                .header("transfer-encoding", "chunked")
                .body(chunks(101))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let json: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(json["error"]["code"], "file_too_large");
    for app in [
        http::readonly_router(ui.clone()),
        http::draft_diagnostic_router(ui),
    ] {
        let response = app
            .oneshot(
                Request::post("/v1/messages/send-file?kind=file_transfer&filename=a.txt")
                    .body(Body::from("synthetic"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn valid_uploads_enter_the_shared_queue_for_both_targets() {
    let app = http::router(UiService::start(UiConfig::default()));
    for query in [
        "kind=file_transfer&filename=%E6%B5%8B%E8%AF%95%20%231%3F.txt",
        "kind=name&name=example&filename=a.txt",
        "kind=name&name=example&chat_type=contact&filename=a.txt",
        "kind=name&name=example&chat_type=group&filename=a.txt",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/v1/messages/send-file?{query}"))
                    .body(Body::from("synthetic"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    }
}
