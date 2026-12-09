// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "linux", test))]
pub(crate) mod regions;

use crate::{
    draft,
    error::ReadError,
    model::{Rect, UiNode, UiSnapshot},
    ui::Target,
    wechat::ConversationTarget,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    pub target: ConversationTarget,
    pub text: String,
}

impl SendRequest {
    pub fn validate(&self) -> Result<(), ReadError> {
        if !self.target.is_valid() || !draft::valid_text(&self.text) || self.text.trim().is_empty()
        {
            return Err(ReadError::InvalidSendRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct SendResult {
    pub state: &'static str,
    pub chat: String,
    pub text_chars: usize,
    pub captured_at_unix_ms: u64,
    pub confirmation_source: &'static str,
}

pub(crate) struct SendPlan {
    pub editor: draft::Editor,
    pub button: Target,
}

impl SendPlan {
    pub(crate) fn matches_draft_window(&self, editor: &draft::Editor) -> bool {
        self.editor.pid == editor.pid
            && self.editor.control.name == editor.control.name
            && self.button.frame == editor.control.frame
            && self.button.frame_name == editor.control.frame_name
    }
}

pub(crate) fn is_button_candidate(
    snapshot: &UiSnapshot,
    node: &UiNode,
    frame: usize,
    editor_bounds: Rect,
) -> bool {
    node.role == "button"
        && ["发送", "Send"].contains(&node.name.as_str())
        && snapshot.is_visible(node)
        && snapshot.frame_of(node) == Some(frame)
        // 排除聊天正文里可能出现的同名按钮。
        && node.bounds.is_some_and(|bounds| bounds.y >= editor_bounds.y)
}

pub(crate) fn plan(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
    text: &str,
) -> Result<SendPlan, ReadError> {
    // 已有草稿的拒绝由外层完整写入流程完成；此处必须逐字确认本次准备的内容仍在原会话中。
    let ready = draft::verified_editor(snapshot, requested, text)
        .map_err(|_| ReadError::SendControlUnavailable)?;
    let editor = snapshot
        .node(ready.node_id)
        .ok_or(ReadError::SendControlUnavailable)?;
    let frame = snapshot
        .frame_of(editor)
        .and_then(|id| snapshot.node(id))
        .ok_or(ReadError::SendControlUnavailable)?;
    let area = editor.bounds.ok_or(ReadError::SendControlUnavailable)?;
    let buttons: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| {
            !n.name_truncated && n.state.enabled && is_button_candidate(snapshot, n, frame.id, area)
        })
        .collect();
    let button = match buttons.as_slice() {
        [button] => *button,
        _ => return Err(ReadError::SendControlUnavailable),
    };
    let bounds = button.bounds.ok_or(ReadError::SendControlUnavailable)?;
    let mut ancestor = Some(button);
    while let Some(n) = ancestor {
        if n.role != "application"
            && (!n.state.enabled || !n.bounds.is_some_and(|b| b.contains(bounds)))
        {
            return Err(ReadError::SendControlUnavailable);
        }
        ancestor = n.parent.and_then(|id| snapshot.node(id));
    }
    Ok(SendPlan {
        editor: ready,
        button: Target {
            frame: frame.bounds.ok_or(ReadError::SendControlUnavailable)?,
            frame_name: frame.name.clone(),
            bounds,
            name: button.name.clone(),
        },
    })
}

pub(crate) enum Confirmation {
    Readback,
    #[cfg(any(target_os = "linux", test))]
    DeleteEvent,
}

pub(crate) fn accepted(
    chat: String,
    text: &str,
    captured_at_unix_ms: u64,
    confirmation: Confirmation,
) -> SendResult {
    SendResult {
        state: "accepted_by_ui",
        chat,
        text_chars: text.chars().count(),
        captured_at_unix_ms,
        confirmation_source: match confirmation {
            Confirmation::Readback => "ui_editor_cleared",
            #[cfg(any(target_os = "linux", test))]
            Confirmation::DeleteEvent => "ui_editor_delete_event",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{UiNode, UiState};

    pub(super) fn prepared() -> (UiSnapshot, ConversationTarget, String) {
        let mut s: UiSnapshot =
            serde_json::from_str(include_str!("../tests/fixtures/visible-friend.json")).unwrap();
        let text = "示例发送正文".to_owned();
        let editor = s
            .nodes
            .iter_mut()
            .find(|n| n.role == "text" && n.name == "示例好友")
            .unwrap();
        editor.text = Some(text.clone());
        let frame = s.nodes.iter().find(|n| n.role == "frame").unwrap();
        let frame_id = frame.id;
        let b = frame.bounds.unwrap();
        s.nodes.push(UiNode {
            id: s.nodes.len(),
            parent: Some(frame_id),
            role: "button".into(),
            name: "发送".into(),
            name_truncated: false,
            bounds: Some(Rect {
                x: b.x + b.width - 80,
                y: b.y + b.height - 40,
                width: 60,
                height: 24,
            }),
            state: UiState {
                showing: true,
                visible: true,
                enabled: true,
                ..UiState::default()
            },
            interfaces: vec![],
            text: None,
            text_truncated: false,
        });
        (
            s,
            ConversationTarget::Name {
                name: "示例好友".into(),
                chat_type: None,
            },
            text,
        )
    }

    #[test]
    fn send_plan_stays_in_the_window_where_the_draft_was_written() {
        let (snapshot, target, text) = prepared();
        let planned = plan(&snapshot, &target, &text).unwrap();
        let mut editor = draft::editor(&snapshot, &target).unwrap();
        editor.control.bounds.height += 1;
        assert!(planned.matches_draft_window(&editor));
        editor.control.frame.x += 1;
        assert!(!planned.matches_draft_window(&editor));
        editor.control.frame.x -= 1;
        editor.pid += 1;
        assert!(!planned.matches_draft_window(&editor));
    }

    #[test]
    fn send_button_must_be_enabled_unique_and_below_the_editor() {
        let (mut s, target, text) = prepared();
        assert!(plan(&s, &target, &text).is_ok());
        s.nodes.last_mut().unwrap().state.enabled = false;
        assert!(plan(&s, &target, &text).is_err());
        s.nodes.last_mut().unwrap().state.enabled = true;
        let mut extra = s.nodes.last().unwrap().clone();
        extra.id = s.nodes.len();
        s.nodes.push(extra);
        assert!(plan(&s, &target, &text).is_err());
        s.nodes.pop();
        s.nodes.last_mut().unwrap().bounds.as_mut().unwrap().y = 100;
        assert!(plan(&s, &target, &text).is_err());
    }

    #[test]
    fn accepted_response_reports_editor_clearance() {
        for (confirmation, source) in [
            (Confirmation::Readback, "ui_editor_cleared"),
            (Confirmation::DeleteEvent, "ui_editor_delete_event"),
        ] {
            let result = accepted("文件传输助手".into(), "测试🙂", 42, confirmation);
            assert_eq!(
                serde_json::to_value(result).unwrap(),
                serde_json::json!({
                    "state": "accepted_by_ui",
                    "chat": "文件传输助手",
                    "text_chars": 3,
                    "captured_at_unix_ms": 42,
                    "confirmation_source": source
                })
            );
        }
    }

    #[test]
    fn send_requires_nonblank_text() {
        assert!(
            SendRequest {
                target: ConversationTarget::FileTransfer {},
                text: " \n\t".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            SendRequest {
                target: ConversationTarget::FileTransfer {},
                text: "中文\n🙂".into()
            }
            .validate()
            .is_ok()
        );
    }
}
