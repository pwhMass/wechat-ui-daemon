// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
use std::time::Duration;

use super::{Backend, read_capture};
#[cfg(target_os = "linux")]
use super::{CaptureKind, XAction, capture_with, x_action};
use crate::{
    error::ReadError,
    model::{CurrentMessages, UiSnapshot},
    telemetry,
    wechat::{self, ConversationTarget, ReadRequest},
};

pub(in crate::ui) async fn read_target(
    config: &Backend,
    request: ReadRequest,
) -> Result<CurrentMessages, ReadError> {
    #[cfg(target_os = "linux")]
    let _manual_guard = crate::runtime::linux::trial::automatic()?;
    #[cfg(target_os = "linux")]
    crate::runtime::linux::trial::check(&request.target)?;
    #[cfg(target_os = "linux")]
    if config.reuse_index && !crate::runtime::linux::trial::active() {
        let current = tokio::time::timeout(Duration::from_secs(15), async {
            config
                .session
                .lock()
                .await
                .read_if_current(&request.target, request.limit)
                .await
        })
        .await
        .map_err(|_| ReadError::CaptureTimedOut)??;
        if let Some(snapshot) = current {
            return telemetry::measure_sync("parse_messages", || {
                wechat::read_current(&snapshot, request.limit)
            });
        }
    }
    let snapshot = open_target(config, &request.target).await?;
    let selected = wechat::navigation::select(&snapshot, &request.target)?;
    let messages = read_capture(config, request.limit).await?;
    telemetry::measure_sync("parse_messages", || {
        wechat::navigation::read_selected(&messages, &selected, request.limit)
    })
}

pub(super) async fn open_target(
    config: &Backend,
    requested: &ConversationTarget,
) -> Result<UiSnapshot, ReadError> {
    #[cfg(target_os = "linux")]
    {
        telemetry::measure("open_target", async {
            let mut access = tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.search_access().await
            })
            .await
            .map_err(|_| ReadError::CaptureTimedOut)??;
            let result = async {
                // Focus the main window before querying geometry, then use only
                // the live search result. Never fall back to a sidebar click.
                x_action(config, access.focus_target(), XAction::NavigateFocus).await?;
                tokio::time::timeout(Duration::from_secs(5), access.start(requested))
                    .await
                    .map_err(|_| ReadError::CaptureTimedOut)??;
                let (target, popup) =
                    telemetry::measure("search_results", access.candidate(requested)).await?;
                x_action(config, target, XAction::NavigateClick { popup }).await?;
                telemetry::measure("search_opened", access.opened(requested)).await
            }
            .await;
            // Cleanup runs on success and failure. A foreign query is preserved;
            // no editor text is changed, and an uncertain click is never retried.
            let cleanup = tokio::time::timeout(Duration::from_secs(3), access.close())
                .await
                .map_err(|_| ReadError::ConversationChanged)
                .and_then(|r| r);
            config
                .session
                .lock()
                .await
                .search_finished((result.is_ok() && cleanup.is_ok()).then(|| requested.clone()));
            cleanup?;
            result?;
            let snapshot = capture_with(config, CaptureKind::Navigation).await?;
            let selected = wechat::navigation::select(&snapshot, requested)?;
            wechat::navigation::verify_open(&snapshot, &selected)?;
            Ok(snapshot)
        })
        .await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (config, requested);
        Err(ReadError::UnsupportedPlatform)
    }
}
