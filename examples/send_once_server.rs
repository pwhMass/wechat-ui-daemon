// SPDX-License-Identifier: MIT
//! 手动单条验收：仅允许向文件传输助手提交固定测试文字，持久标记防止再次提交。
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{error::Error, fs::OpenOptions, io, path::Path};
use tracing_subscriber::EnvFilter;
use wechat_ui_daemon::{
    http,
    ui::{UiConfig, UiService},
};

const MARKER: &str = "/tmp/wechat-send-perf-001-server.guard";

fn authorize(body: &[u8], marker: &Path) -> Result<(), StatusCode> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if value != json!({"target":{"kind":"file_transfer"},"text":"发送性能测试-001"}) {
        return Err(StatusCode::FORBIDDEN);
    }
    // 标记在调用业务流程之前创建。响应丢失、进程退出或重启都不能再次提交；不删除标记。
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        })?;
    Ok(())
}

async fn restrict(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if request.method() == Method::GET
        && matches!(
            path,
            "/health" | "/v1/messages/current" | "/v1/wechat/login/status"
        )
    {
        return next.run(request).await;
    }
    if request.method() != Method::POST || path != "/v1/messages/send" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (parts, body) = request.into_parts();
    let bytes = match to_bytes(body, 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    if let Err(status) = authorize(&bytes, Path::new(MARKER)) {
        return status.into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,wechat_ui_daemon::telemetry=debug")),
        )
        .init();
    let config = UiConfig::from_env()?;
    if config.pid.is_none() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "WECHAT_UI_PID is required").into(),
        );
    }
    let ui = UiService::start(config);
    let app = http::mixed_diagnostic_router(ui).layer(middleware::from_fn(restrict));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:18702").await?;
    tracing::info!("single approved send diagnostic ready");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_other_payloads_and_durably_accepts_the_exact_payload_once() {
        let marker =
            std::env::temp_dir().join(format!("wechat-send-guard-unit-{}", std::process::id()));
        assert!(!marker.exists());
        let allowed =
            json!({"target":{"kind":"file_transfer"},"text":"发送性能测试-001"}).to_string();
        assert_eq!(authorize(b"{}", &marker), Err(StatusCode::FORBIDDEN));
        assert_eq!(authorize(b"invalid", &marker), Err(StatusCode::BAD_REQUEST));
        assert!(!marker.exists());
        assert_eq!(authorize(allowed.as_bytes(), &marker), Ok(()));
        assert_eq!(
            authorize(allowed.as_bytes(), &marker),
            Err(StatusCode::CONFLICT)
        );
        std::fs::remove_file(marker).unwrap(); // 仅删除单元测试自身的临时标记。
    }
}
