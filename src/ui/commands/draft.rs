// SPDX-License-Identifier: MIT

use std::time::Duration;

#[cfg(target_os = "linux")]
use super::accessibility;
use super::{Backend, capture, conversation::open_target};
#[cfg(target_os = "linux")]
use crate::wechat::ConversationTarget;
use crate::{
    draft::{self, DraftRequest, DraftResult},
    error::ReadError,
    send::SendRequest,
    telemetry,
};

pub(in crate::ui) struct PreparedDraft {
    pub(in crate::ui) result: DraftResult,
    editor: draft::Editor,
}

pub(super) struct PreparedSendDraft {
    pub(super) editor: draft::Editor,
    #[cfg(target_os = "linux")]
    pub(super) window: Option<accessibility::CheckedWindow>,
}

pub(in crate::ui) async fn prepare_draft(
    config: &Backend,
    request: DraftRequest,
) -> Result<PreparedDraft, ReadError> {
    telemetry::measure("prepare_draft", async {
        #[cfg(target_os = "linux")]
        if config.reuse_index {
            return prepare_draft_indexed(config, request).await;
        }
        let snapshot = open_target(config, &request.target).await?;
        let expected = draft::prepare(&snapshot, &request.target)?;
        #[cfg(target_os = "linux")]
        let written = config
            .session
            .lock()
            .await
            .set_draft(&request.target, &expected, &request.text)
            .await;
        #[cfg(not(target_os = "linux"))]
        let written: Result<(), ReadError> = Err(ReadError::UnsupportedPlatform);

        match written {
            // 即使方法返回超时或 false，内容也可能已改变；只能继续观察，不能再次写入。
            Ok(()) | Err(ReadError::DraftOutcomeUnknown) => {}
            Err(error) => return Err(error),
        }
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if crate::ui::auth::Operation::current().is_some_and(|op| op.check().is_err()) {
                return Err(ReadError::DraftOutcomeUnknown);
            }
            if let Ok(Ok(after)) = tokio::time::timeout_at(end, capture(config)).await
                && after.pid == expected.pid
                && let Ok(result) = draft::verify(&after, &request.target, &request.text)
            {
                return Ok(PreparedDraft {
                    result,
                    editor: expected,
                });
            }
            if tokio::time::Instant::now() >= end {
                return Err(ReadError::DraftOutcomeUnknown);
            }
            telemetry::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
}

#[cfg(target_os = "linux")]
async fn prepare_draft_indexed(
    config: &Backend,
    request: DraftRequest,
) -> Result<PreparedDraft, ReadError> {
    let (mut access, _) = write_draft_indexed(config, &request.target, &request.text).await?;
    let result = verify_draft_indexed(&mut access, &request.target, &request.text).await?;
    Ok(PreparedDraft {
        result,
        editor: access.into_editor(),
    })
}

#[cfg(target_os = "linux")]
async fn write_draft_indexed(
    config: &Backend,
    target: &ConversationTarget,
    text: &str,
) -> Result<(accessibility::DraftAccess, bool), ReadError> {
    let access = tokio::time::timeout(Duration::from_secs(15), async {
        if crate::runtime::linux::trial::active() {
            // Do not reuse a lookalike chat title. Require a fresh Features result.
            return Ok(None);
        }
        config.session.lock().await.draft_target(target).await
    })
    .await
    .map_err(|_| ReadError::CaptureTimedOut)??;
    let access = match access {
        Some(access) => access,
        None => {
            open_target(config, target).await?;
            tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.draft_target(target).await
            })
            .await
            .map_err(|_| ReadError::CaptureTimedOut)??
            .ok_or(ReadError::DraftEditorUnavailable)?
        }
    };
    // Editing changes the editor region only; sending invalidates messages at the click.
    crate::runtime::linux::trial::check(target)?;
    let acknowledged = match access.write(text).await {
        Ok(()) => true,
        Err(ReadError::DraftOutcomeUnknown) => false,
        Err(error) => return Err(error),
    };
    Ok((access, acknowledged))
}

#[cfg(target_os = "linux")]
async fn verify_draft_indexed(
    access: &mut accessibility::DraftAccess,
    target: &ConversationTarget,
    text: &str,
) -> Result<DraftResult, ReadError> {
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if crate::ui::auth::Operation::current().is_some_and(|op| op.check().is_err()) {
            return Err(ReadError::DraftOutcomeUnknown);
        }
        if let Ok(Ok(result)) = tokio::time::timeout_at(end, access.verify(target, text)).await {
            return Ok(result);
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::DraftOutcomeUnknown);
        }
        telemetry::sleep(Duration::from_millis(150)).await;
    }
}

pub(super) async fn prepare_send_draft(
    config: &Backend,
    request: &SendRequest,
) -> Result<PreparedSendDraft, ReadError> {
    #[cfg(target_os = "linux")]
    if config.reuse_index {
        return telemetry::measure("prepare_draft", async {
            let (mut access, acknowledged) =
                write_draft_indexed(config, &request.target, &request.text).await?;
            // 正常写入后，聚焦后的发送计划会核对正文。写入结果不明时，先只读等待，绝不重写。
            if !acknowledged {
                verify_draft_indexed(&mut access, &request.target, &request.text).await?;
            }
            let (editor, window) = access.into_send_target();
            Ok(PreparedSendDraft {
                editor,
                window: acknowledged.then_some(window),
            })
        })
        .await;
    }
    let prepared = prepare_draft(
        config,
        DraftRequest {
            target: request.target.clone(),
            text: request.text.clone(),
        },
    )
    .await?;
    Ok(PreparedSendDraft {
        editor: prepared.editor,
        #[cfg(target_os = "linux")]
        window: None,
    })
}
