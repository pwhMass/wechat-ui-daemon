// SPDX-License-Identifier: MIT

use std::time::Duration;

use super::{Backend, XAction, capture, x_action};
use crate::{
    error::ReadError,
    login::{self, LoginMethod, LoginResult, LoginState, QrImage},
    telemetry,
};

pub(in crate::ui) async fn read_qr(config: &Backend) -> Result<QrImage, ReadError> {
    #[cfg(target_os = "linux")]
    let _guard = crate::runtime::linux::trial::automatic()?;
    telemetry::measure("read_qr", async {
        let snapshot = capture(config).await?;
        let target = login::qr_target(&snapshot)?;
        let png = x_action(config, target.clone(), XAction::Qr).await?;
        let after = capture(config).await?;
        // 截图期间页面可能已跳转或二维码控件已变，只有前后目标一致才返回图像。
        if after.pid != snapshot.pid || login::qr_target(&after)? != target {
            return Err(ReadError::WindowChanged);
        }
        Ok(QrImage {
            png,
            captured_at_unix_ms: snapshot.captured_at_unix_ms,
        })
    })
    .await
}

pub(in crate::ui) async fn start_login(
    config: &Backend,
    method: LoginMethod,
) -> Result<LoginResult, ReadError> {
    telemetry::measure("start_login", async {
        let snapshot = dismiss_login_error(config, capture(config).await?).await?;
        let Some((action, target)) = login::plan(&snapshot, method)? else {
            return Ok(LoginResult {
                action: "none",
                status: login::status(&snapshot),
            });
        };
        x_action(config, target.clone(), XAction::Focus).await?;
        let fresh = capture(config).await?;
        // 聚焦后重新规划，使用新页面上的按钮位置；页面已自然前进时无需再点击。
        let Some((fresh_action, target)) = login::plan(&fresh, method)? else {
            return Ok(LoginResult {
                action: "none",
                status: login::status(&fresh),
            });
        };
        if snapshot.pid != fresh.pid || fresh_action != action {
            return Err(ReadError::WindowChanged);
        }
        x_action(config, target, XAction::Click).await?;
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = tokio::time::timeout_at(end, capture(config))
                .await
                .map_err(|_| ReadError::ActionOutcomeUnknown)?
                .map_err(|_| ReadError::ActionOutcomeUnknown)?;
            let status = login::status(&snapshot);
            let observed = match action {
                "clicked_login" => matches!(
                    status.state,
                    LoginState::WaitingForConfirmation
                        | LoginState::LoggedIn
                        | LoginState::BlockedByPopup
                ),
                "shown_qr" | "refreshed_qr" => status.state == LoginState::WaitingForScan,
                _ => false,
            };
            if observed {
                return Ok(LoginResult { action, status });
            }
            if tokio::time::Instant::now() >= end {
                return Err(ReadError::ActionOutcomeUnknown);
            }
            telemetry::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
}

/// Status has its own key-reference region; QR and login actions still capture their pages.
pub(in crate::ui) async fn read_status(
    config: &Backend,
) -> Result<crate::login::LoginStatus, ReadError> {
    #[cfg(target_os = "linux")]
    let _guard = crate::runtime::linux::trial::automatic()?;
    if !config.reuse_index {
        return capture(config)
            .await
            .map(|snapshot| crate::login::status(&snapshot));
    }
    #[cfg(target_os = "linux")]
    {
        tokio::time::timeout(Duration::from_secs(15), async {
            config.session.lock().await.login_status().await
        })
        .await
        .unwrap_or(Err(ReadError::CaptureTimedOut))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config;
        Err(ReadError::UnsupportedPlatform)
    }
}

// Only this explicit command acknowledges the known login-error notice. Status
// reads and the background event observer never click or initiate a login.
async fn dismiss_login_error(
    config: &Backend,
    snapshot: crate::model::UiSnapshot,
) -> Result<crate::model::UiSnapshot, ReadError> {
    let Some(target) = login::notice::target(&snapshot) else {
        return Ok(snapshot);
    };
    notice_action(config, &target, true).await?;
    let fresh = capture(config).await?;
    if fresh.pid != snapshot.pid || login::notice::target(&fresh).as_ref() != Some(&target) {
        return Err(ReadError::WindowChanged);
    }
    notice_action(config, &target, false).await?;
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let after = tokio::time::timeout_at(end, capture(config))
            .await
            .map_err(|_| ReadError::ActionOutcomeUnknown)?
            .map_err(|_| ReadError::ActionOutcomeUnknown)?;
        if after.pid != snapshot.pid {
            return Err(ReadError::WindowChanged);
        }
        if !login::notice::present(&after) {
            return Ok(after);
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::ActionOutcomeUnknown);
        }
        telemetry::sleep(Duration::from_millis(100)).await;
    }
}

async fn notice_action(
    config: &Backend,
    target: &login::notice::NoticeTarget,
    focus: bool,
) -> Result<(), ReadError> {
    let action = if let Some(anchor) = &target.anchor {
        #[cfg(not(target_os = "linux"))]
        let _ = anchor;
        XAction::LoginNotice {
            #[cfg(target_os = "linux")]
            focus,
            #[cfg(target_os = "linux")]
            anchor: anchor.clone(),
        }
    } else if focus {
        XAction::Focus
    } else {
        XAction::Click
    };
    x_action(config, target.button.clone(), action)
        .await
        .map(|_| ())
}
