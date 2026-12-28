// SPDX-License-Identifier: MIT

use super::{
    capture::{Captured, Scope},
    object::{read_node, text_proxy},
};
use crate::{
    draft::{self, Editor},
    error::ReadError,
    telemetry,
    ui::UiConfig,
    wechat::ConversationTarget,
};
use atspi::{
    ObjectRefOwned,
    proxy::editable_text::EditableTextProxy,
    zbus::{Connection, proxy::CacheProperties},
};
use std::time::Duration;

pub(super) async fn set_draft(
    captured: Captured,
    config: &UiConfig,
    requested: &ConversationTarget,
    expected: &Editor,
    text: &str,
) -> Result<(), ReadError> {
    // node_id 只用于定位 captured 内的引用，写入前仍直接读取该对象，不能相信旧正文。
    let current = draft::prepare(&captured.snapshot, requested)?;
    if !expected.same_target(&current) {
        return Err(ReadError::DraftEditorUnavailable);
    }
    let object = captured
        .objects
        .get(current.node_id)
        .ok_or(ReadError::DraftEditorUnavailable)?;
    let parent = captured
        .snapshot
        .node(current.node_id)
        .and_then(|n| n.parent);
    // 在写入前最后核对目标对象的名称、位置、状态和内容。检查与写入不是客户端原子操作，
    // 串行 worker 只排除本服务请求之间的干扰，不能锁住其他程序或人工操作。
    let (live, _) = tokio::time::timeout(
        Duration::from_secs(5),
        read_node(
            &captured.bus,
            object,
            current.node_id,
            parent,
            Scope::Full,
            "editor",
        ),
    )
    .await
    .map_err(|_| ReadError::CaptureTimedOut)?
    .map_err(|_| ReadError::DraftEditorUnavailable)?
    .ok_or(ReadError::DraftEditorUnavailable)?;
    if live.role != "text"
        || live.name != expected.control.name
        || live.bounds != Some(expected.control.bounds)
        || !live.state.enabled
        || !live.state.editable
        || !["org.a11y.atspi.Text", "org.a11y.atspi.EditableText"]
            .iter()
            .all(|i| live.interfaces.iter().any(|s| s == i))
    {
        return Err(ReadError::DraftEditorUnavailable);
    }
    if live.text_truncated || live.text.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err(ReadError::DraftNotEmpty);
    }
    write_empty_editor(&captured.bus, object, config, expected.pid, text).await
}

/// 调用方已实时确认目标、接口、可编辑状态及空正文。这里紧接着做最终字符数检查并设置，
/// 不再完整读取一次同一编辑框；仍只允许一次设置，失败或超时不重试。
pub(super) async fn write_empty_editor(
    bus: &Connection,
    object: &ObjectRefOwned,
    config: &UiConfig,
    expected_pid: u32,
    text: &str,
) -> Result<(), ReadError> {
    if config.find_process()? != expected_pid {
        return Err(ReadError::DraftEditorUnavailable);
    }
    let destination = object.name().ok_or(ReadError::DraftEditorUnavailable)?;
    let readable = text_proxy(bus, object)
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?;
    // 写入前必须直接确认 CharacterCount 为 0；读取层对负计数的兼容处理，
    // 不能成为把未知内容当成空草稿并覆盖的依据。
    match telemetry::bus_call("editor", "Text.CharacterCount", readable.character_count()).await {
        Ok(0) => {}
        Ok(n) if n > 0 => return Err(ReadError::DraftNotEmpty),
        _ => return Err(ReadError::DraftEditorUnavailable),
    }
    let proxy = EditableTextProxy::builder(bus)
        .destination(destination.as_str())
        .map_err(|_| ReadError::DraftEditorUnavailable)?
        .path(object.path().as_str())
        .map_err(|_| ReadError::DraftEditorUnavailable)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?;
    // 只设置文本，不发送按键、回车、剪贴板粘贴或“发送”按钮动作。最多尝试一次。
    crate::runtime::linux::trial::check(&crate::wechat::ConversationTarget::FileTransfer {})?;
    crate::ui::auth::before(crate::ui::auth::Effect::Draft)?;
    telemetry::draft_write_attempted();
    match telemetry::measure("set_text_once", async {
        telemetry::bus_call(
            "editor",
            "EditableText.SetTextContents",
            proxy.set_text_contents(text),
        )
        .await
        .map_err(|_| ReadError::DraftOutcomeUnknown)
    })
    .await
    {
        Ok(true) => Ok(()),
        _ => Err(ReadError::DraftOutcomeUnknown),
    }
}
