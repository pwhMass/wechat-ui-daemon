// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

use super::{
    Backend, XAction, capture,
    draft::{PreparedSendDraft, prepare_send_draft},
    x_action,
};
#[cfg(target_os = "linux")]
use super::{CaptureKind, accessibility, capture_with};
#[cfg(target_os = "linux")]
use crate::draft;
use crate::{
    error::ReadError,
    model::UiSnapshot,
    send::{self, Confirmation, SendRequest, SendResult},
    telemetry::{self, Context},
};

pub(in crate::ui) async fn send_message(
    config: &Backend,
    request: SendRequest,
) -> Result<SendResult, ReadError> {
    telemetry::measure("send_message", async {
        // 在当前 worker 内直接复用流程，不能重新排队等待自己的草稿任务，否则会死锁或交错。
        #[cfg(target_os = "linux")]
        let _manual_guard = crate::runtime::linux::trial::automatic()?;
        #[cfg(target_os = "linux")]
        crate::runtime::linux::trial::check(&request.target)?;
        #[cfg(target_os = "linux")]
        crate::runtime::linux::trial::reserve(&request.target, &request.text)?;
        let mut prepared = prepare_send_draft(config, &request).await?;
        let mut observation = focus_draft_window(config, &mut prepared).await?;
        let (planned, regional) = capture_send_plan(config, &mut observation, &request).await?;
        if !planned.matches_draft_window(&prepared.editor) {
            #[cfg(target_os = "linux")]
            config.session.lock().await.invalidate();
            return Err(ReadError::SendControlUnavailable);
        }
        #[cfg(target_os = "linux")]
        let editor = match bind_send_editor(config, &observation, &planned.editor, regional).await {
            Ok(editor) => editor,
            Err(error) => {
                config.session.lock().await.invalidate();
                return Err(error);
            }
        };
        #[cfg(not(target_os = "linux"))]
        let _ = regional;

        // 先订阅以免漏掉 X11 返回前的事件，再用实际按下前的时点排除过早通知。
        #[cfg(target_os = "linux")]
        let pressed_at = Arc::new(OnceLock::new());
        #[cfg(target_os = "linux")]
        let (mut updates, _delete_trace) = {
            let session = config.session.lock().await;
            let updates = session.send_updates();
            let trace = if updates.is_some() {
                session.trace_send_deletions(
                    &editor,
                    pressed_at.clone(),
                    request.text.encode_utf16().count(),
                )
            } else {
                None
            };
            (updates, trace)
        };
        #[cfg(not(target_os = "linux"))]
        let mut updates: Option<watch::Receiver<()>> = None;

        // 从这里开始只允许一次发送点击；点击回复不明时，直接回读确认。
        #[cfg(target_os = "linux")]
        crate::runtime::linux::trial::check(&request.target)?;
        let click_confirmed = match x_action(
            config,
            planned.button,
            XAction::SendClick {
                #[cfg(target_os = "linux")]
                request: Some((request.target.clone(), request.text.clone())),
                #[cfg(target_os = "linux")]
                pressed_at: pressed_at.clone(),
                #[cfg(target_os = "linux")]
                window: observation
                    .checked_window
                    .and_then(accessibility::CheckedWindow::into_click_check),
            },
        )
        .await
        {
            Ok(_) => true,
            Err(ReadError::ActionOutcomeUnknown) => false,
            Err(ReadError::WindowChanged) => return Err(ReadError::SendControlUnavailable),
            Err(error) => return Err(error),
        };
        #[cfg(not(target_os = "linux"))]
        let _ = click_confirmed;
        let end = tokio::time::Instant::now() + Duration::from_secs(8);
        #[cfg(target_os = "linux")]
        if click_confirmed
            && let Some(updates) = &mut updates
            && let Some(&pressed_at) = pressed_at.get()
            && let Some(at) = editor
                .wait_for_deletion(updates, pressed_at, request.text.encode_utf16().count())
                .await
        {
            return Ok(send::accepted(
                planned.editor.control.name,
                &request.text,
                at,
                Confirmation::DeleteEvent,
            ));
        }
        loop {
            let sampled_at = tokio::time::Instant::now();
            if let Some(receiver) = &mut updates {
                receiver.borrow_and_update();
            }
            #[cfg(target_os = "linux")]
            let observed = tokio::time::timeout_at(end, editor.cleared_at()).await;
            #[cfg(not(target_os = "linux"))]
            let observed: Result<
                Result<Option<u64>, ReadError>,
                tokio::time::error::Elapsed,
            > = Ok(Err(ReadError::UnsupportedPlatform));
            match observed {
                Ok(Ok(Some(at))) => {
                    return Ok(send::accepted(
                        planned.editor.control.name,
                        &request.text,
                        at,
                        Confirmation::Readback,
                    ));
                }
                Ok(Err(
                    ReadError::ConversationChanged
                    | ReadError::ProcessNotFound
                    | ReadError::SendOutcomeUnknown,
                ))
                | Err(_) => break,
                _ => {}
            }
            if tokio::time::Instant::now() >= end {
                break;
            }
            wait_for_send_update(&mut updates, sampled_at, end).await;
        }
        #[cfg(target_os = "linux")]
        config.session.lock().await.invalidate();
        Err(ReadError::SendOutcomeUnknown)
    })
    .await
}

async fn wait_for_send_update<T>(
    updates: &mut Option<watch::Receiver<T>>,
    sampled_at: tokio::time::Instant,
    end: tokio::time::Instant,
) -> bool {
    let started = tokio::time::Instant::now();
    let retry_at = (started + Duration::from_millis(150)).min(end);
    let mut by_event = false;
    if let Some(receiver) = updates {
        match tokio::time::timeout_at(retry_at, receiver.changed()).await {
            Ok(Ok(())) => {
                by_event = true;
                // 合并短时间内的文本删除通知，避免重复读取输入框。
                let earliest = (sampled_at + Duration::from_millis(10)).min(retry_at);
                tokio::time::sleep_until(earliest).await;
            }
            Ok(Err(_)) => {
                *updates = None;
                tokio::time::sleep_until(retry_at).await;
            }
            Err(_) => {}
        }
    } else {
        tokio::time::sleep_until(retry_at).await;
    }
    Context::current().stage(
        "send_confirmation_wait",
        if by_event { "event" } else { "timer" },
        started.into_std(),
    );
    by_event
}

#[derive(Default)]
struct SendObservation {
    #[cfg(target_os = "linux")]
    access: Option<accessibility::SendAccess>,
    #[cfg(target_os = "linux")]
    checked_window: Option<accessibility::CheckedWindow>,
}

async fn focus_draft_window(
    config: &Backend,
    prepared: &mut PreparedSendDraft,
) -> Result<SendObservation, ReadError> {
    // 聚焦前不采集控件。发送聚焦后仍须用现有定位实时核对输入框与发送按钮。
    #[cfg(target_os = "linux")]
    let access = if config.reuse_index {
        config.session.lock().await.current_send_access().ok()
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let focused = Arc::new(OnceLock::new());
    let mut window = prepared.editor.control.clone();
    window.bounds = window.frame;
    x_action(
        config,
        window,
        XAction::SendFocus {
            #[cfg(target_os = "linux")]
            focused: focused.clone(),
        },
    )
    .await
    .map_err(|_| ReadError::SendControlUnavailable)?;
    #[cfg(target_os = "linux")]
    let focused = focused.get().copied();
    Ok(SendObservation {
        #[cfg(target_os = "linux")]
        access,
        #[cfg(target_os = "linux")]
        checked_window: prepared
            .window
            .take()
            .filter(|window| focused.is_some_and(|focused| window.matches_focus(focused))),
    })
}

async fn capture_send_plan(
    config: &Backend,
    observation: &mut SendObservation,
    request: &SendRequest,
) -> Result<(send::SendPlan, bool), ReadError> {
    let fresh = send_capture(config, observation, request.text.encode_utf16().count()).await?;
    let regional = fresh.observation.is_none();
    match send::plan(&fresh, &request.target, &request.text) {
        #[cfg(target_os = "linux")]
        Err(error) if config.reuse_index && regional => {
            // 定位快照中的父链可能已失效。仅在点击前用完整采集重新核对。
            let controls = capture_send_controls(config, observation, error.code()).await?;
            Ok((
                send::plan(&controls, &request.target, &request.text)?,
                false,
            ))
        }
        result => Ok((result?, regional)),
    }
}

#[cfg(target_os = "linux")]
async fn bind_send_editor(
    config: &Backend,
    observation: &SendObservation,
    editor: &draft::Editor,
    regional: bool,
) -> Result<accessibility::SendEditor, ReadError> {
    if regional {
        return observation
            .access
            .as_ref()
            .ok_or(ReadError::SendControlUnavailable)?
            .send_editor(editor);
    }
    config.session.lock().await.current_send_editor(editor)
}

async fn send_capture(
    config: &Backend,
    observation: &mut SendObservation,
    expected_count: usize,
) -> Result<UiSnapshot, ReadError> {
    #[cfg(target_os = "linux")]
    if config.reuse_index {
        let observed = tokio::time::timeout(Duration::from_secs(15), async {
            if observation.access.is_none() {
                observation.checked_window = None;
                observation.access = Some(config.session.lock().await.send_access().await?);
            }
            observation
                .access
                .as_ref()
                .unwrap()
                .snapshot(expected_count, observation.checked_window.as_ref())
                .await
        })
        .await
        .unwrap_or(Err(ReadError::CaptureTimedOut));
        match observed {
            Ok((snapshot, reused_window)) => {
                if !reused_window {
                    observation.checked_window = None;
                }
                return Ok(snapshot);
            }
            Err(ReadError::DraftOutcomeUnknown) => return Err(ReadError::DraftOutcomeUnknown),
            Err(error) => return capture_send_controls(config, observation, error.code()).await,
        }
    }
    let _ = (observation, expected_count);
    capture(config).await
}

#[cfg(target_os = "linux")]
async fn capture_send_controls(
    config: &Backend,
    observation: &mut SendObservation,
    reason: &'static str,
) -> Result<UiSnapshot, ReadError> {
    observation.access = None;
    observation.checked_window = None;
    let controls = capture_with(config, CaptureKind::Controls(reason)).await?;
    observation.access = config.session.lock().await.current_send_access().ok();
    Ok(controls)
}

#[cfg(test)]
mod send_wait_tests {
    use super::*;
    use tokio::time::Instant;

    #[tokio::test]
    async fn notification_during_observation_wakes_the_next_read_once() {
        let (sender, mut receiver) = watch::channel(());
        receiver.borrow_and_update();
        sender.send_replace(());
        sender.send_replace(());
        let mut updates = Some(receiver);
        let now = Instant::now();
        assert!(wait_for_send_update(&mut updates, now, now + Duration::from_secs(1)).await);
        assert!(!updates.as_mut().unwrap().has_changed().unwrap());
    }

    #[tokio::test]
    async fn closed_channel_returns_to_the_timer() {
        let (sender, receiver) = watch::channel(());
        drop(sender);
        let mut updates = Some(receiver);
        let now = Instant::now();
        assert!(!wait_for_send_update(&mut updates, now, now + Duration::from_millis(1)).await);
        assert!(updates.is_none());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod send_region_tests {
    use super::*;
    use crate::{
        ui::{UiConfig, commands::read_target},
        wechat::{self, ConversationTarget, ReadRequest},
    };
    use std::time::Instant;

    const DRAFT: &str = "发送区域验证草稿🙂";

    async fn probe_editor(
        editor: &accessibility::SendEditor,
        label: &'static str,
    ) -> Result<Option<u64>, ReadError> {
        let context = Context::current();
        let start = Instant::now();
        let result = context.scope(editor.cleared_at()).await;
        context.complete(
            label,
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        result
    }

    async fn probe_draft_lookup(
        config: &Backend,
        target: &ConversationTarget,
        label: &'static str,
    ) {
        let context = Context::current();
        let start = Instant::now();
        let result = context
            .scope(async { config.session.lock().await.draft_target(target).await })
            .await;
        context.complete(
            label,
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        assert!(result.unwrap().is_some());
    }

    #[tokio::test]
    #[ignore = "manual draft-only send-control acceptance; NEVER clicks send"]
    async fn live_regions_without_sending() {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter("info,wechat_ui_daemon::telemetry=debug")
            .try_init()
            .unwrap();
        let config = Backend::new(UiConfig::from_env().unwrap(), true);
        let request = SendRequest {
            target: ConversationTarget::FileTransfer {},
            text: DRAFT.into(),
        };
        let initial = capture(&config).await.unwrap();
        let initial_editor = draft::prepare(&initial, &request.target).unwrap();
        assert!(initial_editor.control.name == "文件传输助手");
        let editor = config
            .session
            .lock()
            .await
            .current_send_editor(&initial_editor)
            .unwrap();
        assert!(
            probe_editor(&editor, "probe_empty_editor")
                .await
                .unwrap()
                .is_some()
        );
        let mut prepared = prepare_send_draft(&config, &request).await.unwrap();
        let mut observation = focus_draft_window(&config, &mut prepared).await.unwrap();
        let context = Context::current();
        let start = Instant::now();
        let result = context
            .scope(capture_send_plan(&config, &mut observation, &request))
            .await;
        context.complete(
            "probe_after_focus",
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        let (planned, regional) = result.unwrap();
        assert!(regional && planned.matches_draft_window(&prepared.editor));
        let editor = bind_send_editor(&config, &observation, &planned.editor, regional)
            .await
            .unwrap();
        assert!(
            probe_editor(&editor, "probe_pending_editor")
                .await
                .unwrap()
                .is_none()
        );
        // 测试发送点击的缓存策略，不实际调用 X11 点击。
        XAction::SendClick {
            request: None,
            pressed_at: Arc::new(OnceLock::new()),
            window: observation
                .checked_window
                .take()
                .and_then(accessibility::CheckedWindow::into_click_check),
        }
        .invalidate_before(&mut *config.session.lock().await);
        probe_draft_lookup(&config, &request.target, "probe_retained_draft_lookup").await;
        let full = capture(&config).await.unwrap();
        let control = send::plan(&full, &request.target, &request.text).unwrap();
        assert!(planned.button == control.button && control.matches_draft_window(&prepared.editor));
        let full_editor = bind_send_editor(&config, &observation, &control.editor, false)
            .await
            .unwrap();
        assert!(
            probe_editor(&full_editor, "probe_full_editor")
                .await
                .unwrap()
                .is_none()
        );

        x_action(&config, planned.button, XAction::Focus)
            .await
            .unwrap();
        probe_draft_lookup(&config, &request.target, "probe_invalidated_draft_lookup").await;

        let mut updates = config.session.lock().await.send_updates();
        assert!(updates.is_some(), "expected a live AT-SPI subscription");
        let before_switch = tokio::time::Instant::now();
        read_target(
            &config,
            ReadRequest {
                target: ConversationTarget::Name {
                    name: "微信团队".into(),
                    chat_type: None,
                },
                limit: 100,
            },
        )
        .await
        .unwrap();
        assert!(
            wait_for_send_update(
                &mut updates,
                before_switch,
                tokio::time::Instant::now() + Duration::from_secs(1)
            )
            .await
        );
        assert!(matches!(
            probe_editor(&editor, "probe_changed_chat").await,
            Err(ReadError::ConversationChanged)
        ));
        read_target(
            &config,
            ReadRequest {
                target: request.target,
                limit: 100,
            },
        )
        .await
        .unwrap();
        let restored = capture(&config).await.unwrap();
        let before = wechat::read_current(&initial, 100).unwrap();
        let after = wechat::read_current(&restored, 100).unwrap();
        assert!(
            before.items.iter().map(|i| &i.text).collect::<Vec<_>>()
                == after.items.iter().map(|i| &i.text).collect::<Vec<_>>(),
            "history changed; contents omitted"
        );
        config.session.lock().await.shutdown().await;
        println!(
            "SEND_REGION_RESULT {{\"passed\":true,\"send_clicks\":0,\"history_unchanged\":true}}"
        );
    }
}
