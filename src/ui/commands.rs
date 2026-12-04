// SPDX-License-Identifier: MIT

mod conversation;
mod draft;
mod login;
mod send;

pub(super) use conversation::read_target;
pub(super) use draft::prepare_draft;
pub(super) use login::{read_qr, start_login};
pub(super) use send::send_message;

use super::{Backend, Target};
#[cfg(target_os = "linux")]
use super::{accessibility, x11};
#[cfg(target_os = "linux")]
use crate::telemetry::Context;
use crate::{error::ReadError, model::UiSnapshot, telemetry};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

pub(super) async fn capture(config: &Backend) -> Result<UiSnapshot, ReadError> {
    telemetry::measure("capture", async {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.full().await
            })
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = config;
            Err(ReadError::UnsupportedPlatform)
        }
    })
    .await
}

pub(super) async fn read_capture(config: &Backend) -> Result<UiSnapshot, ReadError> {
    if !config.reuse_index {
        return capture(config).await;
    }
    telemetry::measure("read_observation", async {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.read().await
            })
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = config;
            Err(ReadError::UnsupportedPlatform)
        }
    })
    .await
}

#[derive(Clone, Copy)]
enum XAction {
    Focus,
    Click,
    SendFocus,
    SendClick,
    Qr,
}

#[cfg(target_os = "linux")]
impl XAction {
    fn keeps_write_index(self) -> bool {
        matches!(self, Self::SendFocus | Self::SendClick)
    }

    fn invalidate_before(self, session: &mut accessibility::Session) {
        if self.keeps_write_index() {
            session.invalidate_messages();
        } else {
            session.invalidate();
        }
    }
}

async fn x_action(config: &Backend, target: Target, action: XAction) -> Result<Vec<u8>, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let bound_config = {
            let mut session = config.session.lock().await;
            action.invalidate_before(&mut session);
            session.bound_config()
        };
        // X11 是阻塞 I/O，放到阻塞线程运行；每条连接自行限制 I/O 总时长。
        // 不能用外层 timeout 丢弃 JoinHandle：阻塞任务不会因此停止，延迟点击仍可能发生。
        let context = Context::current();
        let queued = Instant::now();
        let result = tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                context.queue("blocking_started", queued.elapsed().as_secs_f64() * 1000.0);
                telemetry::measure_sync(
                    match action {
                        XAction::Focus | XAction::SendFocus => "x11_focus",
                        XAction::Click | XAction::SendClick => "x11_click",
                        XAction::Qr => "qr_pixels",
                    },
                    || match action {
                        XAction::Focus | XAction::SendFocus => {
                            x11::focus(&bound_config, &target).map(|_| Vec::new())
                        }
                        XAction::Click | XAction::SendClick => {
                            x11::click(&bound_config, &target, || {
                                if matches!(action, XAction::SendClick) {
                                    telemetry::send_click_attempted();
                                }
                            })
                            .map(|_| Vec::new())
                        }
                        XAction::Qr => x11::qr_png(&bound_config, &target),
                    },
                )
            })
        })
        .await
        .unwrap_or(Err(ReadError::ActionOutcomeUnknown));
        if action.keeps_write_index() && result.is_err() {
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
