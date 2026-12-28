// SPDX-License-Identifier: MIT

#[cfg(any(target_os = "linux", test))]
pub(crate) mod search;

use super::{
    ConversationTarget, CurrentConversation, current_conversation, read_conversation,
    validate_limit,
};
use crate::{
    error::ReadError,
    login::{self, LoginState},
    model::{CurrentMessages, UiSnapshot},
    ui::Target,
};

pub(crate) struct Selection {
    pub title: String,
    pub control: Target,
}

/// 确认右侧会话，不依赖左侧列表是否存在或是否显示目标行。
/// 名称搜索的歧义判断由搜索结果区域负责；此处只绑定已经打开的会话。
pub(crate) fn select(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
) -> Result<Selection, ReadError> {
    if snapshot.truncated || !snapshot.issues.is_empty() {
        return Err(ReadError::IncompleteSnapshot);
    }
    match login::status(snapshot).state {
        LoginState::LoggedIn => {}
        LoginState::Unknown => return Err(ReadError::LoginUnknown),
        LoginState::BlockedByPopup => return Err(ReadError::PopupBlocked),
        _ => return Err(ReadError::WechatNotLoggedIn),
    }
    let chat = current_conversation(snapshot)?;
    if !matches_title(requested, &chat.editor.name) {
        return Err(ReadError::ConversationNotOpened);
    }
    let frame = snapshot
        .frame_of(chat.editor)
        .and_then(|id| snapshot.node(id))
        .ok_or(ReadError::ConversationChanged)?;
    Ok(Selection {
        title: chat.editor.name.clone(),
        control: Target {
            frame: frame.bounds.ok_or(ReadError::ConversationChanged)?,
            frame_name: frame.name.clone(),
            bounds: chat.editor.bounds.ok_or(ReadError::TargetNotVisible)?,
            name: chat.editor.name.clone(),
        },
    })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn sidebar(snapshot: &UiSnapshot) -> Result<&crate::model::UiNode, ReadError> {
    let mut lists = snapshot
        .nodes
        .iter()
        .filter(|n| is_sidebar(n) && snapshot.is_visible(n));
    let list = lists.next().ok_or(ReadError::AmbiguousConversation)?;
    if lists.next().is_some() {
        return Err(ReadError::AmbiguousConversation);
    }
    Ok(list)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_sidebar(node: &crate::model::UiNode) -> bool {
    node.role == "list" && ["会话", "Chats"].contains(&node.name.as_str()) && !node.name_truncated
}

pub(crate) fn matches_title(target: &ConversationTarget, title: &str) -> bool {
    match target {
        #[cfg(target_os = "linux")]
        ConversationTarget::FileTransfer {} if crate::runtime::linux::trial::active() => {
            title == "文件传输助手"
        }
        ConversationTarget::FileTransfer {} => ["文件传输助手", "File Transfer"].contains(&title),
        ConversationTarget::Name { name, .. } => name == title,
    }
}

pub(crate) fn verify_open<'a>(
    snapshot: &'a UiSnapshot,
    selected: &Selection,
) -> Result<CurrentConversation<'a>, ReadError> {
    let conversation = current_conversation(snapshot)?;
    // 列表中的目标存在，不代表右侧已完成切换；返回前还要核对实际消息区的会话名。
    if conversation.editor.name != selected.title {
        return Err(ReadError::ConversationNotOpened);
    }
    Ok(conversation)
}

pub(crate) fn read_selected(
    snapshot: &UiSnapshot,
    selected: &Selection,
    limit: usize,
) -> Result<CurrentMessages, ReadError> {
    validate_limit(limit)?;
    Ok(read_conversation(
        snapshot,
        verify_open(snapshot, selected)?,
        limit,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_chat_does_not_depend_on_sidebar_rows() {
        for (json, name) in [
            (
                include_str!("../../tests/fixtures/visible-friend.json"),
                "示例好友",
            ),
            (
                include_str!("../../tests/fixtures/visible-group.json"),
                "示例群聊",
            ),
        ] {
            let mut snapshot: UiSnapshot = serde_json::from_str(json).unwrap();
            // 模拟左侧没有目标或已经复用成其他预览，不影响右侧的实际归属。
            let sidebar_id = sidebar(&snapshot).unwrap().id;
            for n in &mut snapshot.nodes {
                if n.parent == Some(sidebar_id) {
                    n.name = "其他会话".into();
                }
            }
            let target = ConversationTarget::Name {
                name: name.into(),
                chat_type: None,
            };
            let selected = select(&snapshot, &target).unwrap();
            assert_eq!(read_selected(&snapshot, &selected, 20).unwrap().chat, name);
            assert!(matches!(
                select(
                    &snapshot,
                    &ConversationTarget::Name {
                        name: "不匹配".into(),
                        chat_type: None
                    }
                ),
                Err(ReadError::ConversationNotOpened)
            ));
            snapshot.truncated = true;
            assert!(matches!(
                select(&snapshot, &target),
                Err(ReadError::IncompleteSnapshot)
            ));
        }
    }
}
