// SPDX-License-Identifier: MIT

use std::time::Duration;

use super::{Backend, XAction, capture, read_capture, x_action};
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
    if let Ok(snapshot) = read_capture(config).await
        && let Ok(selected) = wechat::navigation::select(&snapshot, &request.target)
        && let Ok(messages) = wechat::navigation::read_selected(&snapshot, &selected, request.limit)
    {
        return Ok(messages);
    }
    let snapshot = open_target(config, &request.target).await?;
    telemetry::measure_sync("parse_messages", || {
        wechat::read_current(&snapshot, request.limit)
    })
}

pub(super) async fn open_target(
    config: &Backend,
    requested: &ConversationTarget,
) -> Result<UiSnapshot, ReadError> {
    telemetry::measure("open_target", async {
        let snapshot = capture(config).await?;
        let selected = wechat::navigation::select(&snapshot, requested)?;
        // 已打开正确目标时直接读；再次点击既无必要，也可能影响客户端的手势判定。
        match wechat::navigation::read_selected(&snapshot, &selected, 1) {
            Ok(_) => return Ok(snapshot),
            Err(ReadError::NoCurrentConversation | ReadError::ConversationNotOpened) => {}
            Err(error) => return Err(error),
        }
        let navigation_error = |error| match error {
            ReadError::WindowChanged => ReadError::ConversationChanged,
            ReadError::ActionOutcomeUnknown => ReadError::ConversationNotOpened,
            other => other,
        };
        x_action(config, selected.control.clone(), XAction::Focus)
            .await
            .map_err(navigation_error)?;
        let fresh = capture(config).await?;
        let ready = wechat::navigation::select(&fresh, requested)?;
        // 聚焦可能改变布局或让列表刷新，旧坐标不能直接继续使用。
        // 允许预览内容更新，但标题、控件位置和窗口必须仍与最初选择一致。
        if !selected.same_location(&ready) || snapshot.pid != fresh.pid {
            return Err(ReadError::ConversationChanged);
        }
        x_action(config, ready.control.clone(), XAction::Click)
            .await
            .map_err(navigation_error)?;
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            // 点击后只观察、不再点击。用同一个截止时间约束后续采集，避免每轮重置预算。
            // 此时失败不代表点击未生效，所以报告结果未确认，交由调用方先检查界面。
            let after = tokio::time::timeout_at(end, capture(config))
                .await
                .map_err(|_| ReadError::ConversationNotOpened)?
                .map_err(|_| ReadError::ConversationNotOpened)?;
            if after.pid != fresh.pid {
                return Err(ReadError::ConversationChanged);
            }
            // 不能只相信新出现的标题；列表中的目标仍需唯一，且未移动或被替换。
            let observed = wechat::navigation::select(&after, requested)?;
            if !ready.same_location(&observed) {
                return Err(ReadError::ConversationChanged);
            }
            match wechat::navigation::read_selected(&after, &observed, 1) {
                Ok(_) => return Ok(after),
                Err(ReadError::NoCurrentConversation | ReadError::ConversationNotOpened) => {}
                Err(error) => return Err(error),
            }
            if tokio::time::Instant::now() >= end {
                return Err(ReadError::ConversationNotOpened);
            }
            telemetry::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
}
