// SPDX-License-Identifier: MIT

use std::time::Duration;
use tokio::sync::watch;

#[cfg(target_os = "linux")]
use super::accessibility;
use super::{Backend, XAction, capture, draft::prepare_send_draft, x_action};
use crate::{
    draft,
    error::ReadError,
    model::UiSnapshot,
    send::{self, SendRequest, SendResult},
    telemetry::{self, Context},
};

pub(in crate::ui) async fn send_message(
    config: &Backend,
    request: SendRequest,
) -> Result<SendResult, ReadError> {
    telemetry::measure("send_message", async {
        // 在当前 worker 内直接复用流程，不能重新排队等待自己的草稿任务，否则会死锁或交错。
        let prepared = prepare_send_draft(config, &request).await?;
        let mut observation = focus_draft_window(config, &prepared).await?;
        let (planned, regional) = capture_send_plan(config, &mut observation, &request).await?;
        if !planned.matches_draft_window(&prepared) {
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

        // 点击前订阅。每次读取前标记已知通知，读取期间收到的通知仍可立即唤醒下一轮。
        #[cfg(target_os = "linux")]
        let mut updates = config.session.lock().await.send_updates();
        #[cfg(not(target_os = "linux"))]
        let mut updates: Option<watch::Receiver<()>> = None;

        // 从这里开始只允许一次发送点击；响应丢失也不能重发，后续只读观察。
        match x_action(config, planned.button, XAction::SendClick).await {
            Ok(_) | Err(ReadError::ActionOutcomeUnknown) => {}
            Err(ReadError::WindowChanged) => return Err(ReadError::SendControlUnavailable),
            Err(error) => return Err(error),
        }
        let end = tokio::time::Instant::now() + Duration::from_secs(8);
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

async fn wait_for_send_update(
    updates: &mut Option<watch::Receiver<()>>,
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
        started.elapsed().as_secs_f64() * 1000.0,
    );
    by_event
}

#[derive(Default)]
struct SendObservation {
    #[cfg(target_os = "linux")]
    access: Option<accessibility::SendAccess>,
}

async fn focus_draft_window(
    config: &Backend,
    editor: &draft::Editor,
) -> Result<SendObservation, ReadError> {
    // 聚焦前不采集控件。发送聚焦后仍须用现有定位实时核对输入框与发送按钮。
    let observation = SendObservation {
        #[cfg(target_os = "linux")]
        access: if config.reuse_index {
            config.session.lock().await.current_send_access().ok()
        } else {
            None
        },
    };
    let mut window = editor.control.clone();
    window.bounds = window.frame;
    x_action(config, window, XAction::SendFocus)
        .await
        .map_err(|_| ReadError::SendControlUnavailable)?;
    Ok(observation)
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
        Err(_) if config.reuse_index && regional => {
            // 定位快照中的父链可能已失效。仅在点击前用完整采集重新核对。
            let full = full_send_capture(config, observation).await?;
            Ok((send::plan(&full, &request.target, &request.text)?, false))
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
                observation.access = Some(config.session.lock().await.send_access().await?);
            }
            observation
                .access
                .as_ref()
                .unwrap()
                .snapshot(expected_count)
                .await
        })
        .await
        .unwrap_or(Err(ReadError::CaptureTimedOut));
        match observed {
            Ok(snapshot) => return Ok(snapshot),
            Err(ReadError::DraftOutcomeUnknown) => return Err(ReadError::DraftOutcomeUnknown),
            Err(_) => {}
        }
        // 回退只读完整采集，绝不重试草稿写入或点击。
        return full_send_capture(config, observation).await;
    }
    let _ = (observation, expected_count);
    capture(config).await
}

#[cfg(target_os = "linux")]
async fn full_send_capture(
    config: &Backend,
    observation: &mut SendObservation,
) -> Result<UiSnapshot, ReadError> {
    observation.access = None;
    let full = capture(config).await?;
    observation.access = config.session.lock().await.current_send_access().ok();
    Ok(full)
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
        let prepared = prepare_send_draft(&config, &request).await.unwrap();
        let mut observation = focus_draft_window(&config, &prepared).await.unwrap();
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
        assert!(regional && planned.matches_draft_window(&prepared));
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
        XAction::SendClick.invalidate_before(&mut *config.session.lock().await);
        probe_draft_lookup(&config, &request.target, "probe_retained_draft_lookup").await;
        let full = capture(&config).await.unwrap();
        let control = send::plan(&full, &request.target, &request.text).unwrap();
        assert!(planned.button == control.button && control.matches_draft_window(&prepared));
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
