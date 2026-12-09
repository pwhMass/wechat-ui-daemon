// SPDX-License-Identifier: MIT

use super::Backend;
use crate::{
    error::ReadError,
    image_send::{ImageRequest, ImageResult},
};

pub(in crate::ui) async fn send_image(
    config: &Backend,
    request: ImageRequest,
) -> Result<ImageResult, ReadError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (config, request);
        Err(ReadError::UnsupportedPlatform)
    }
    #[cfg(target_os = "linux")]
    {
        send_linux(config, request).await
    }
}

#[cfg(target_os = "linux")]
async fn send_linux(config: &Backend, request: ImageRequest) -> Result<ImageResult, ReadError> {
    use super::{XAction, conversation::open_target, x_action};
    use crate::{telemetry, ui::x11};
    use std::{
        sync::{Arc, OnceLock},
        time::Duration,
    };

    telemetry::measure("send_image", async {
        let prepared: Result<_, ReadError> = async {
            let access = config.session.lock().await.send_access().await?;
            let prepared =
                telemetry::measure("image_prepare", access.prepare_image(&request.target)).await?;
            Ok(prepared.map(|(editor, revision)| (access, editor, revision)))
        }
        .await;
        let (access, editor, revision) = match prepared {
            Ok(Some(prepared)) => prepared,
            Ok(None)
            | Err(
                ReadError::NoCurrentConversation
                | ReadError::ConversationChanged
                | ReadError::IncompleteSnapshot,
            ) => {
                // 刚登录时可能还没打开任何聊天，连 SendAccess 都无法建立。
                // 此处尚未粘贴，可以先导航；粘贴后的错误不经过这条重试路径。
                open_target(config, &request.target).await?;
                let access = config.session.lock().await.send_access().await?;
                let (editor, revision) = access
                    .prepare_image(&request.target)
                    .await?
                    .ok_or(ReadError::ConversationNotOpened)?;
                (access, editor, revision)
            }
            Err(error) => return Err(error),
        };
        let bound = config.session.lock().await.bound_config();
        let send_editor = access.send_editor(&editor)?;
        let mut insertions = access.image_updates();
        config.session.lock().await.invalidate_messages();
        let focus_config = bound.clone();
        let focus_target = editor.control.clone();
        let focus_revision = revision.clone();
        let context = telemetry::Context::current();
        let focused = tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                let focused = x11::focus(&focus_config, &focus_target)?;
                x11::click(&focus_config, &focus_target, 0, Some(focused), || {
                    if focus_revision.is_current() {
                        Ok(())
                    } else {
                        focus_revision.trace_rejected("image_focus_before_click", None);
                        Err(ReadError::WindowChanged)
                    }
                })?;
                Ok::<_, ReadError>(focused)
            })
        })
        .await
        .map_err(|_| ReadError::X11Unavailable)??;

        // owner 线程只在这里粘贴一次；后续超时仅观察，绝不重新注入图片。
        let mut clipboard = x11::ImageClipboard::paste(
            bound,
            editor.control.clone(),
            request.mime(),
            request.bytes.clone(),
        )
        .await?;
        telemetry::measure("image_clipboard_transfer", clipboard.consumed()).await?;
        let signaled = match &mut insertions {
            Some(updates) => {
                telemetry::measure("image_insert_event", async {
                    Ok(send_editor
                        .wait_for_image(updates, clipboard.pasted_at)
                        .await)
                })
                .await?
            }
            None => false,
        };
        let end = tokio::time::Instant::now() + Duration::from_secs(12);
        let button = loop {
            match tokio::time::timeout_at(
                end,
                telemetry::measure(
                    "image_send_controls",
                    access.image_button(&editor, &revision),
                ),
            )
            .await
            {
                Ok(Ok(button)) => break button,
                Ok(Err(ReadError::ImagePrepareUnknown))
                    if !signaled && tokio::time::Instant::now() < end =>
                {
                    telemetry::sleep(Duration::from_millis(150)).await;
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(ReadError::ImagePrepareUnknown),
            }
        };
        // 图像已经进入 Qt 文档，此时可以结束 selection owner，不依赖发送阶段继续提供数据。
        drop(clipboard);
        let pressed_at = Arc::new(OnceLock::new());
        let (mut deletions, _trace) = {
            let session = config.session.lock().await;
            (
                session.send_updates(),
                session.trace_send_deletions(&send_editor, pressed_at.clone(), 1),
            )
        };
        match x_action(
            config,
            button,
            XAction::SendClick {
                pressed_at: pressed_at.clone(),
                window: Some((focused, revision)),
            },
        )
        .await
        {
            Ok(_) | Err(ReadError::ActionOutcomeUnknown) => {}
            Err(ReadError::WindowChanged) => return Err(ReadError::SendControlUnavailable),
            Err(error) => return Err(error),
        }
        let end = tokio::time::Instant::now() + Duration::from_secs(8);
        if let (Some(updates), Some(&at)) = (&mut deletions, pressed_at.get())
            && let Some(captured_at) = send_editor.wait_for_deletion(updates, at, 1).await
        {
            return Ok(request.accepted(
                editor.control.name,
                captured_at,
                "ui_editor_delete_event",
            ));
        }
        loop {
            match tokio::time::timeout_at(end, send_editor.cleared_at()).await {
                Ok(Ok(Some(at))) => {
                    return Ok(request.accepted(editor.control.name, at, "ui_editor_cleared"));
                }
                Ok(Ok(None)) if tokio::time::Instant::now() < end => {
                    telemetry::sleep(Duration::from_millis(150)).await;
                }
                _ => return Err(ReadError::SendOutcomeUnknown),
            }
        }
    })
    .await
}
