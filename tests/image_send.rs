// SPDX-License-Identifier: MIT

use axum::{
    body::{Body, Bytes},
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use image::{DynamicImage, ImageFormat};
use std::io::Cursor;
use tower::ServiceExt;
use wechat_ui_daemon::{
    error::ReadError,
    http,
    image_send::{ImageRequest, MAX_IMAGE_BYTES},
    ui::{UiConfig, UiService},
    wechat::ConversationTarget,
};

fn encoded(format: ImageFormat) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(16, 12)
        .write_to(&mut output, format)
        .unwrap();
    output.into_inner()
}

#[test]
fn png_and_jpeg_headers_are_accepted_and_other_formats_are_rejected() {
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        assert!(
            ImageRequest::new(ConversationTarget::FileTransfer {}, encoded(format).into()).is_ok()
        );
    }
    for bytes in [Bytes::new(), Bytes::from_static(b"\x89PNG\r\n\x1a\n")] {
        assert!(matches!(
            ImageRequest::new(ConversationTarget::FileTransfer {}, bytes),
            Err(ReadError::InvalidImage)
        ));
    }
    assert!(matches!(
        ImageRequest::new(
            ConversationTarget::FileTransfer {},
            Bytes::from_static(b"GIF89a........")
        ),
        Err(ReadError::UnsupportedImage)
    ));
}

#[test]
fn the_size_limit_includes_exactly_100_mib() {
    let mut bytes = encoded(ImageFormat::Png);
    bytes.resize(MAX_IMAGE_BYTES, 0);
    assert!(ImageRequest::new(ConversationTarget::FileTransfer {}, bytes.into()).is_ok());
}

#[tokio::test]
async fn image_upload_validates_before_ui_and_diagnostic_routes_stay_read_only() {
    let service = UiService::start(UiConfig::default());
    let app = http::router(service.clone());
    for (query, bytes, status) in [
        (
            "kind=invalid",
            encoded(ImageFormat::Png),
            StatusCode::BAD_REQUEST,
        ),
        (
            "kind=name&name=",
            encoded(ImageFormat::Jpeg),
            StatusCode::BAD_REQUEST,
        ),
        (
            "kind=name&name=example&chat_type=friend",
            encoded(ImageFormat::Png),
            StatusCode::BAD_REQUEST,
        ),
        (
            "kind=file_transfer&chat_type=contact",
            encoded(ImageFormat::Png),
            StatusCode::BAD_REQUEST,
        ),
        (
            "kind=file_transfer&other=1",
            encoded(ImageFormat::Png),
            StatusCode::BAD_REQUEST,
        ),
        (
            "kind=file_transfer",
            b"GIF89a........".to_vec(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "kind=file_transfer",
            vec![0; MAX_IMAGE_BYTES + 1],
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/v1/messages/send-image?{query}"))
                    .body(Body::from(bytes))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{query}");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let json: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(json["error"]["code"].is_string());
    }
    let response = http::readonly_router(service)
        .oneshot(
            Request::post("/v1/messages/send-image?kind=file_transfer")
                .body(Body::from(encoded(ImageFormat::Png)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn valid_upload_reaches_the_queue_for_both_target_types() {
    let app = http::router(UiService::start(UiConfig::default()));
    for query in [
        "kind=file_transfer",
        "kind=name&name=example",
        "kind=name&name=example&chat_type=contact",
        "kind=name&name=example&chat_type=group",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/v1/messages/send-image?{query}"))
                    .body(Body::from(encoded(ImageFormat::Jpeg)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED, "{query}");
    }
}
