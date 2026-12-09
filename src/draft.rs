// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use crate::{
    error::ReadError,
    model::UiSnapshot,
    ui::Target,
    wechat::{self, ConversationTarget},
};

// 实测客户端的 Text.CharacterCount 按 UTF-16 计数；2000 个 Unicode 标量最多占 4000 个单元，
// 能在现有 4096 的控件正文读取上限内完整回读，包括补充平面的表情。
const MAX_TEXT_CHARS: usize = 2000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRequest {
    pub target: ConversationTarget,
    pub text: String,
}

impl DraftRequest {
    pub fn validate(&self) -> Result<(), ReadError> {
        if !self.target.is_valid() || !valid_text(&self.text) {
            return Err(ReadError::InvalidDraftRequest);
        }
        Ok(())
    }
}

pub(crate) fn valid_text(text: &str) -> bool {
    (1..=MAX_TEXT_CHARS).contains(&text.chars().count())
        && !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
}

#[derive(Debug, Serialize)]
pub struct DraftResult {
    pub state: &'static str,
    pub chat: String,
    pub text_chars: usize,
    pub captured_at_unix_ms: u64,
}

impl DraftResult {
    pub(crate) fn ready(chat: String, text: &str, captured_at_unix_ms: u64) -> Self {
        Self {
            state: "draft_ready",
            chat,
            text_chars: text.chars().count(),
            captured_at_unix_ms,
        }
    }
}

pub(crate) struct Editor {
    pub pid: u32,
    pub node_id: usize,
    pub control: Target,
}

impl Editor {
    #[cfg(target_os = "linux")]
    pub fn same_target(&self, other: &Self) -> bool {
        // node_id 仅在各自快照内有效，不能拿不同快照的编号作身份比较。
        self.pid == other.pid && self.control == other.control
    }
}

pub(crate) fn editor(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
) -> Result<Editor, ReadError> {
    let selected =
        wechat::navigation::select(snapshot, requested).map_err(|error| match error {
            ReadError::ConversationNotOpened => ReadError::DraftEditorUnavailable,
            other => other,
        })?;
    let conversation =
        wechat::navigation::verify_open(snapshot, &selected).map_err(|error| match error {
            ReadError::ConversationNotOpened => ReadError::DraftEditorUnavailable,
            other => other,
        })?;
    editor_in_open_conversation(snapshot.pid, &selected, conversation)
}

pub(crate) fn editor_in_open_conversation(
    pid: u32,
    selected: &wechat::navigation::Selection,
    conversation: wechat::CurrentConversation<'_>,
) -> Result<Editor, ReadError> {
    let node = conversation.editor;
    if !node.state.enabled
        || !node.state.editable
        || !node.interfaces.iter().any(|i| i == "org.a11y.atspi.Text")
    {
        return Err(ReadError::DraftEditorUnavailable);
    }
    // Text 用于紧邻设置的空框检查和写后正文回读。
    Ok(Editor {
        pid,
        node_id: node.id,
        control: Target {
            frame: selected.control.frame,
            frame_name: selected.control.frame_name.clone(),
            bounds: node.bounds.ok_or(ReadError::DraftEditorUnavailable)?,
            name: node.name.clone(),
        },
    })
}

pub(crate) fn prepare(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
) -> Result<Editor, ReadError> {
    let editor = editor(snapshot, requested)?;
    let node = snapshot
        .node(editor.node_id)
        .ok_or(ReadError::DraftEditorUnavailable)?;
    // 空格、换行也属于已有草稿；重复提交相同文字同样返回冲突，绝不覆盖。
    if node.text_truncated || node.text.as_ref().is_some_and(|text| !text.is_empty()) {
        return Err(ReadError::DraftNotEmpty);
    }
    Ok(editor)
}

pub(crate) fn verify(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
    text: &str,
) -> Result<DraftResult, ReadError> {
    let editor = verified_editor(snapshot, requested, text)?;
    Ok(DraftResult::ready(
        editor.control.name,
        text,
        snapshot.captured_at_unix_ms,
    ))
}

pub(crate) fn verified_editor(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
    text: &str,
) -> Result<Editor, ReadError> {
    let editor = editor(snapshot, requested)?;
    let node = snapshot
        .node(editor.node_id)
        .ok_or(ReadError::DraftOutcomeUnknown)?;
    if node.text_truncated || node.text.as_deref() != Some(text) {
        return Err(ReadError::DraftOutcomeUnknown);
    }
    // 写入后输入框可能自动增高，只核对当前会话和完整正文，不强求编辑框几何保持不变。
    Ok(editor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> UiSnapshot {
        let mut s: UiSnapshot =
            serde_json::from_str(include_str!("../tests/fixtures/visible-friend.json")).unwrap();
        for node in &mut s.nodes {
            if node.role == "text" && node.name == "示例好友" {
                node.text = None;
                node.text_truncated = false;
            }
        }
        s
    }
    fn target() -> ConversationTarget {
        ConversationTarget::Name {
            name: "示例好友".into(),
            chat_type: None,
        }
    }

    #[test]
    fn existing_whitespace_and_same_text_are_conflicts() {
        for text in [" ", "\n", "测试草稿"] {
            let mut s = snapshot();
            let e = prepare(&s, &target()).unwrap();
            s.nodes[e.node_id].text = Some(text.into());
            assert!(matches!(
                prepare(&s, &target()),
                Err(ReadError::DraftNotEmpty)
            ));
        }
    }

    #[test]
    fn verifies_exact_unicode_text_and_allows_editor_resize() {
        let mut s = snapshot();
        let before = prepare(&s, &target()).unwrap();
        let text = "中文\n第二行🙂👨‍👩‍👧‍👦";
        s.nodes[before.node_id].text = Some(text.into());
        s.nodes[before.node_id].bounds.as_mut().unwrap().height += 10;
        let result = verify(&s, &target(), text).unwrap();
        assert_eq!(result.state, "draft_ready");
        assert_eq!(result.text_chars, text.chars().count());
        assert!(matches!(
            verify(&s, &target(), "不同内容"),
            Err(ReadError::DraftOutcomeUnknown)
        ));
        s.nodes[before.node_id].text_truncated = true;
        assert!(matches!(
            verify(&s, &target(), text),
            Err(ReadError::DraftOutcomeUnknown)
        ));
    }

    #[test]
    fn unreadable_or_wrong_conversation_editor_cannot_be_used() {
        let mut s = snapshot();
        let e = prepare(&s, &target()).unwrap();
        s.nodes[e.node_id]
            .interfaces
            .retain(|i| i != "org.a11y.atspi.Text");
        assert!(matches!(
            prepare(&s, &target()),
            Err(ReadError::DraftEditorUnavailable)
        ));
        let mut s = snapshot();
        let e = prepare(&s, &target()).unwrap();
        s.nodes[e.node_id].name = "另一个会话".into();
        for n in &mut s.nodes {
            if n.role == "label" && n.name == "示例好友" {
                n.name = "另一个会话".into();
            }
        }
        // 目标仍在侧栏，但当前消息区属于另一个聊天，不能拿目标存在当作写入依据。
        assert!(matches!(
            prepare(&s, &target()),
            Err(ReadError::DraftEditorUnavailable)
        ));
    }

    #[test]
    fn request_limits_leave_room_for_utf16_readback() {
        let request = |text| DraftRequest {
            target: target(),
            text,
        };
        assert!(request("🙂".repeat(2000)).validate().is_ok());
        assert!(request("字".repeat(2001)).validate().is_err());
        assert!(request(String::new()).validate().is_err());
        assert!(request("中\n文\t🙂".into()).validate().is_ok());
        assert!(request("不允许\r回车".into()).validate().is_err());
        assert!(request("不允许\0空字符".into()).validate().is_err());
    }

    #[test]
    fn english_ui_remains_supported_as_supplementary_regression() {
        let mut s = snapshot();
        for n in &mut s.nodes {
            n.name = match n.name.as_str() {
                "微信" => "Weixin".into(),
                "搜索" => "Search".into(),
                "会话" => "Chats".into(),
                "消息" => "Messages".into(),
                "示例好友" => "File Transfer".into(),
                "示例好友\n示例预览" => "File Transfer\nPreview".into(),
                _ => n.name.clone(),
            };
        }
        let target = ConversationTarget::FileTransfer {};
        let e = prepare(&s, &target).unwrap();
        s.nodes[e.node_id].text = Some("Draft\n🙂".into());
        assert_eq!(
            verify(&s, &target, "Draft\n🙂").unwrap().chat,
            "File Transfer"
        );
    }
}
