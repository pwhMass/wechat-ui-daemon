// SPDX-License-Identifier: MIT

mod conversation;
mod draft;
#[cfg(target_os = "linux")]
pub(super) mod intro;
mod login;
mod media;
mod send;

pub(super) use conversation::read_target;
pub(super) use draft::prepare_draft;
pub(super) use login::{read_qr, read_status, start_login};
pub(super) use media::{send_file, send_image};
pub(super) use send::send_message;

use super::{Backend, Target};
#[cfg(target_os = "linux")]
use super::{accessibility, invalidation::WindowRevision, x11};
#[cfg(target_os = "linux")]
use crate::telemetry::Context;
use crate::{error::ReadError, model::UiSnapshot, telemetry};
#[cfg(target_os = "linux")]
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

pub(super) async fn capture(config: &Backend) -> Result<UiSnapshot, ReadError> {
    capture_with(config, CaptureKind::Full).await
}

#[derive(Clone, Copy)]
enum CaptureKind {
    Full,
    #[cfg(target_os = "linux")]
    Navigation,
    #[cfg(target_os = "linux")]
    Controls(&'static str),
}

async fn capture_with(config: &Backend, kind: CaptureKind) -> Result<UiSnapshot, ReadError> {
    telemetry::measure("capture", async {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(Duration::from_secs(15), async {
                let mut session = config.session.lock().await;
                match kind {
                    CaptureKind::Full => session.full().await,
                    CaptureKind::Navigation if config.reuse_index => session.navigation().await,
                    CaptureKind::Navigation => session.controls("navigate_without_index").await,
                    CaptureKind::Controls(reason) => session.controls(reason).await,
                }
            })
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (config, kind);
            Err(ReadError::UnsupportedPlatform)
        }
    })
    .await
}

pub(super) async fn read_capture(config: &Backend, limit: usize) -> Result<UiSnapshot, ReadError> {
    telemetry::measure("read_observation", async {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(Duration::from_secs(15), async {
                let mut session = config.session.lock().await;
                if config.reuse_index {
                    session.read(limit).await
                } else {
                    session.messages().await
                }
            })
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (config, limit);
            Err(ReadError::UnsupportedPlatform)
        }
    })
    .await
}

enum XAction {
    Focus,
    Click,
    LoginNotice {
        #[cfg(target_os = "linux")]
        focus: bool,
        #[cfg(target_os = "linux")]
        anchor: Target,
    },
    #[cfg(target_os = "linux")]
    NavigateFocus,
    #[cfg(target_os = "linux")]
    NavigateClick {
        popup: crate::model::Rect,
    },
    SendFocus {
        #[cfg(target_os = "linux")]
        focused: Arc<OnceLock<x11::FocusedWindow>>,
    },
    SendClick {
        #[cfg(target_os = "linux")]
        request: Option<(crate::wechat::ConversationTarget, String)>,
        #[cfg(target_os = "linux")]
        pressed_at: Arc<OnceLock<Instant>>,
        #[cfg(target_os = "linux")]
        window: Option<(x11::FocusedWindow, WindowRevision)>,
    },
    Qr,
}

#[cfg(target_os = "linux")]
impl XAction {
    fn keeps_write_index(&self) -> bool {
        matches!(
            self,
            Self::NavigateFocus
                | Self::NavigateClick { .. }
                | Self::SendFocus { .. }
                | Self::SendClick { .. }
        )
    }

    fn invalidate_before(&self, session: &mut accessibility::Session) {
        match self {
            Self::NavigateFocus | Self::SendFocus { .. } => {}
            Self::NavigateClick { .. } | Self::SendClick { .. } => session.invalidate_messages(),
            _ => session.invalidate(),
        }
    }
}

async fn x_action(config: &Backend, target: Target, action: XAction) -> Result<Vec<u8>, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let bound_config = {
            let mut session = config.session.lock().await;
            if matches!(&action, XAction::SendClick { .. }) {
                session.refresh_login().await?;
            }
            action.invalidate_before(&mut session);
            session.bound_config()
        };
        // X11 是阻塞 I/O，放到阻塞线程运行；每条连接自行限制 I/O 总时长。
        // 不能用外层 timeout 丢弃 JoinHandle：阻塞任务不会因此停止，延迟点击仍可能发生。
        let context = Context::current();
        let operation = super::auth::Operation::current();
        let queued = Instant::now();
        let keeps_write_index = action.keeps_write_index();
        let result = tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                context.queue("blocking_started", queued.elapsed().as_secs_f64() * 1000.0);
                telemetry::measure_sync(
                    match action {
                        XAction::Focus | XAction::SendFocus { .. } => "x11_focus",
                        XAction::Click | XAction::SendClick { .. } => "x11_click",
                        XAction::LoginNotice { focus, .. } => {
                            if focus {
                                "login_notice_focus"
                            } else {
                                "login_notice_click"
                            }
                        }
                        XAction::NavigateFocus => "navigation_focus",
                        XAction::NavigateClick { .. } => "navigation_click",
                        XAction::Qr => "qr_pixels",
                    },
                    || match &action {
                        XAction::Focus | XAction::NavigateFocus => {
                            x11::focus(&bound_config, &target).map(|_| Vec::new())
                        }
                        XAction::SendFocus { focused } => {
                            x11::focus(&bound_config, &target).map(|window| {
                                let _ = focused.set(window);
                                Vec::new()
                            })
                        }
                        XAction::NavigateClick { popup } => {
                            x11::click_search(&bound_config, &target, *popup).map(|_| Vec::new())
                        }
                        XAction::LoginNotice { focus, anchor } => {
                            x11::login_notice(&bound_config, &target, anchor, *focus)
                                .map(|_| Vec::new())
                        }
                        XAction::Click | XAction::SendClick { .. } => {
                            // 文件传输助手实测文字发送可零延迟释放。导航和登录继续留 20 ms。
                            let (release_delay_ms, pressed_at, window) = match &action {
                                XAction::SendClick {
                                    pressed_at, window, ..
                                } => (0, Some(pressed_at), window.as_ref()),
                                _ => (20, None, None),
                            };
                            let result = x11::click(
                                &bound_config,
                                &target,
                                release_delay_ms,
                                window.map(|(focused, _)| *focused),
                                || {
                                    if window.is_some_and(|(_, checked)| !checked.is_current()) {
                                        if let Some((_, checked)) = window {
                                            checked.trace_rejected("x11_before_send_click", None);
                                        }
                                        return Err(ReadError::WindowChanged);
                                    }
                                    if let Some(pressed_at) = pressed_at {
                                        if let XAction::SendClick { request, .. } = &action {
                                            crate::runtime::linux::trial::before_click(
                                                request.as_ref(),
                                            )?;
                                        }
                                        if let Some(op) = &operation {
                                            op.before(super::auth::Effect::Send)?;
                                        }
                                        telemetry::send_click_attempted();
                                        let _ = pressed_at.set(Instant::now());
                                    }
                                    Ok(())
                                },
                            );
                            // 先提交 XTEST，再补记保存的时点，避免日志占用按下前的路径。
                            if let Some(&instant) =
                                pressed_at.and_then(|pressed_at| pressed_at.get())
                            {
                                context.send_click_press(instant);
                            }
                            result.map(|_| Vec::new())
                        }
                        XAction::Qr => x11::qr_png(&bound_config, &target),
                    },
                )
            })
        })
        .await
        .unwrap_or(Err(ReadError::ActionOutcomeUnknown));
        if keeps_write_index && result.is_err() {
            config.session.lock().await.invalidate();
        }
        result
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (config, target, action);
        Err(ReadError::UnsupportedPlatform)
    }
}
