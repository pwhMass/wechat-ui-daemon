// SPDX-License-Identifier: MIT

use super::Config;
use crate::{
    http,
    ui::{UiConfig, UiService},
};
use axum::{Json, routing::get};
use nix::unistd::User;
use serde::Serialize;
use std::{future::IntoFuture, io, time::Duration};
use tokio::{
    net::TcpListener,
    sync::oneshot,
    time::{Instant, timeout},
};

mod identity;
mod process;
mod session;
pub(crate) mod trial;

pub(super) async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = identity::load_config()?;
    let user = identity::fixed_user(&config)?;
    let addr = super::listen_address(&config)?;
    if !config.auth_required
        || !addr.ip().is_loopback()
        || !process::candidates(user.uid)?.is_empty()
    {
        return Err(io::Error::other(
            "trial requires authentication, loopback and a fresh managed client",
        )
        .into());
    }
    let auth = if config.auth_required {
        Some(http::auth::Keys::parse(&identity::read_config_file(
            "/etc/wechat-ui-daemon/api-keys",
        )?)?)
    } else {
        None
    };
    let _lock = identity::machine_lock(&user)?;
    identity::check_runtime_dir(&user)?;
    // 先持有全机共享锁，再绑定端口和准备微信；换端口也不能绕过本服务的单实例约定。
    let listener = TcpListener::bind(addr).await?;
    // 即使重启后暂时没有文件上传，也要回收上一次留下的过期源文件。
    // 初始化失败只影响文件接口，不阻止文字、图片和登录管理。
    tokio::spawn(async {
        if let Err(error) = crate::file_send::start_cleanup().await {
            tracing::warn!(code = error.code(), "file staging cleanup unavailable");
        }
    });
    let mut stop = std::pin::pin!(shutdown_signal());
    let mut session = session::Session::default();
    let started = {
        tokio::select! {
            result = prepare(&config, &user, &mut session) => Some(result),
            result = &mut stop => { result?; None }
        }
    };
    let started = match started {
        Some(Ok(started)) => started,
        Some(Err(error)) => {
            session.shutdown().await;
            return Err(error.into());
        }
        None => {
            session.shutdown().await;
            return Ok(());
        }
    };
    if started.mode != "managed" {
        session.shutdown().await;
        return Err(io::Error::other("trial cannot attach to external sessions").into());
    }
    trial::bind(started.identity.pid)?;
    let status = RuntimeStatus {
        state: "running",
        mode: started.mode,
        wechat_pid: started.identity.pid,
    };
    let app = http::trial_routes(started.ui)
        .route("/v1/runtime", get(move || async move { Json(status) }));
    let app = crate::telemetry::http(match auth {
        Some(keys) => keys.protect(app),
        None => app,
    });
    tracing::info!(address = %listener.local_addr()?, mode = started.mode, wechat_pid = started.identity.pid, "UI runtime ready; HTTP listening (login may still be required)");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let mut server = std::pin::pin!(
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .into_future()
    );
    let mut http_finished = false;
    let result = tokio::select! {
        result = &mut server => { http_finished = true; result }
        result = &mut stop => result,
        result = monitor(&mut session, &started.identity) => result,
    };
    let _ = shutdown_tx.send(());
    // 先通知 HTTP 停止并给在途请求短暂收尾时间，再清理自己创建的桌面和微信进程。
    if !http_finished {
        let _ = timeout(Duration::from_secs(5), &mut server).await;
    }
    tracing::info!("stopping owned runtime resources");
    session.shutdown().await;
    result?;
    Ok(())
}

struct Started {
    ui: UiService,
    identity: process::Identity,
    mode: &'static str,
}

#[derive(Clone, Copy, Serialize)]
struct RuntimeStatus {
    state: &'static str,
    mode: &'static str,
    wechat_pid: u32,
}

async fn prepare(
    config: &Config,
    user: &User,
    session: &mut session::Session,
) -> io::Result<Started> {
    let existing = process::select(&process::candidates(user.uid)?)?;
    // 外部实例只连接、不收编到 Session 的 children；服务停止时不会关闭用户原有微信。
    let (pid, address, mode) = match existing {
        Some(pid) => {
            tracing::info!(
                wechat_pid = pid,
                "checking existing WeChat; it will remain externally owned"
            );
            (pid, None, "attached")
        }
        None => {
            tracing::info!("starting managed headless WeChat runtime");
            let (pid, address) = session.start(config, user).await?;
            (pid, Some(address), "managed")
        }
    };
    // exec 初期 /proc 的归属和 exe 可见性可能尚未稳定，托管模式给短暂等待期。
    // 始终检查本次启动的 PID，不在等待期间悄悄换绑到别的微信。
    let identity_deadline = Instant::now() + Duration::from_secs(5);
    let identity = loop {
        session.check()?;
        match process::Identity::capture(pid, user.uid, &config.wechat_path) {
            Ok(identity) => break identity,
            Err(error)
                if mode == "managed"
                    && error.kind() != io::ErrorKind::AlreadyExists
                    && Instant::now() < identity_deadline => {}
            Err(error) => return Err(error),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let ui = UiService::start_with_intro_cleanup(UiConfig::bound_to(pid, address)?);
    let deadline = Instant::now() + Duration::from_secs(if mode == "managed" { 45 } else { 10 });
    loop {
        session.check()?;
        identity.check()?;
        let captured = timeout(
            deadline.saturating_duration_since(Instant::now()),
            ui.snapshot(),
        )
        .await;
        if let Ok(Ok(snapshot)) = &captured
            && snapshot
                .nodes
                .iter()
                .any(|node| node.role == "frame" && node.state.showing && !node.state.defunct)
        {
            // 这里只确认窗口已接入无障碍系统，扫码页也满足条件，不代表账号已登录。
            tracing::info!(wechat_pid = pid, "WeChat accessibility window is available");
            return Ok(Started { ui, identity, mode });
        }
        if mode == "attached" && Instant::now() >= deadline {
            return Err(io::Error::other(
                "existing WeChat is not accessible; enable QT_LINUX_ACCESSIBILITY_ALWAYS_ON before launching it, or stop it explicitly and let this service launch it; it was not restarted",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "managed WeChat did not expose an accessibility window within 45 seconds; inspect private files in /run/wechat-ui-daemon/session-*/",
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn monitor(session: &mut session::Session, identity: &process::Identity) -> io::Result<()> {
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        session.check()?;
        identity.check()?;
    }
}

async fn shutdown_signal() -> io::Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = term.recv() => Ok(()),
    }
}
