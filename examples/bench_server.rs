// SPDX-License-Identifier: MIT
//! 临时 HTTP 诊断入口；默认只读，显式启用草稿后仍不暴露发送或登录操作。
use std::{
    error::Error,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use tracing_subscriber::EnvFilter;
use wechat_ui_daemon::{
    http,
    ui::{UiConfig, UiService},
};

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
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "WECHAT_UI_PID is required for this diagnostic entry",
        )
        .into());
    }
    let port = std::env::var("WECHAT_BENCH_PORT")
        .unwrap_or_else(|_| "18701".into())
        .parse::<u16>()?;
    if port == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "port must be nonzero").into());
    }
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
            .await?;
    tracing::info!(
        port,
        "diagnostic server ready; avoid other UI callers during benchmark"
    );
    let ui = match std::env::var("WECHAT_BENCH_FULL_CAPTURE").as_deref() {
        Ok("1") => UiService::start_full_capture(config),
        Err(std::env::VarError::NotPresent) | Ok("0") => UiService::start(config),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WECHAT_BENCH_FULL_CAPTURE must be 0 or 1",
            )
            .into());
        }
    };
    let router = match std::env::var("WECHAT_BENCH_DRAFT").as_deref() {
        Ok("1") => http::draft_diagnostic_router(ui),
        Err(std::env::VarError::NotPresent) | Ok("0") => http::readonly_router(ui),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WECHAT_BENCH_DRAFT must be 0 or 1",
            )
            .into());
        }
    };
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
