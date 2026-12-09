// SPDX-License-Identifier: MIT

pub(crate) mod navigation;

use serde::Deserialize;

use crate::{
    error::ReadError,
    model::{CurrentMessages, UiNode, UiSnapshot, VisibleChatItem},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatType {
    Contact,
    Group,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationTarget {
    // 必须保留空结构体形式；Serde 的无字段单元变体会忽略额外字段，无法严格拒绝误传参数。
    FileTransfer {},
    Name {
        name: String,
        #[serde(default)]
        chat_type: Option<ChatType>,
    },
}

impl ConversationTarget {
    pub(crate) fn is_valid(&self) -> bool {
        match self {
            Self::FileTransfer {} => true,
            Self::Name { name, .. } => {
                !name.trim().is_empty()
                    && name.chars().count() <= 256
                    && !name.chars().any(char::is_control)
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    pub target: ConversationTarget,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

pub(crate) const DEFAULT_LIMIT: usize = 20;

fn default_limit() -> usize {
    DEFAULT_LIMIT
}

pub(crate) fn validate_limit(limit: usize) -> Result<(), ReadError> {
    if !(1..=100).contains(&limit) {
        return Err(ReadError::InvalidLimit);
    }
    Ok(())
}

impl ReadRequest {
    pub fn validate(&self) -> Result<(), ReadError> {
        validate_limit(self.limit)?;
        if !self.target.is_valid() {
            return Err(ReadError::InvalidReadRequest);
        }
        Ok(())
    }
}

pub fn read_current(snapshot: &UiSnapshot, limit: usize) -> Result<CurrentMessages, ReadError> {
    validate_limit(limit)?;
    Ok(read_conversation(
        snapshot,
        current_conversation(snapshot)?,
        limit,
    ))
}

fn read_conversation(
    snapshot: &UiSnapshot,
    conversation: CurrentConversation<'_>,
    limit: usize,
) -> CurrentMessages {
    let list = conversation.list;
    let editor = conversation.editor;

    // 按子项原顺序读取微信已加载的行，包括视口外的行。
    let rows: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|node| {
            node.parent == Some(list.id) && node.role == "list item" && !node.state.defunct
        })
        .collect();
    let limited = rows.len() > limit;
    // 按 UI 原顺序保留最后 N 项，不按文字去重；相同正文可能对应不同消息或时间分隔项。
    let skip = rows.len().saturating_sub(limit);
    let items = rows
        .into_iter()
        .skip(skip)
        .map(|node| {
            let (text, text_truncated) = if !node.name.is_empty() {
                (Some(node.name.clone()), node.name_truncated)
            } else {
                (node.text.clone(), node.text_truncated)
            };
            VisibleChatItem {
                kind: "list_item",
                text,
                text_truncated,
                bounds: None,
                // 控件文字不足以可靠推断发送者、收发方向或时间，保留未知而不猜测。
                sender: None,
                direction: None,
                timestamp: None,
            }
        })
        .collect();

    CurrentMessages {
        observation: snapshot.observation.clone(),
        chat: editor.name.clone(),
        scope: "loaded",
        captured_at_unix_ms: snapshot.captured_at_unix_ms,
        limited,
        items,
    }
}

// 消息读取和草稿写入共用会话识别，防止两条业务路径对“当前聊天”产生不同判断。
pub(crate) struct CurrentConversation<'a> {
    pub list: &'a UiNode,
    pub editor: &'a UiNode,
}

pub(crate) fn is_messages_list(node: &UiNode) -> bool {
    node.role == "list" && ["消息", "Messages"].contains(&node.name.as_str())
}

pub(crate) fn current_conversation(
    snapshot: &UiSnapshot,
) -> Result<CurrentConversation<'_>, ReadError> {
    if snapshot.truncated || !snapshot.issues.is_empty() {
        return Err(ReadError::IncompleteSnapshot);
    }

    // 中文为主，保留英文别名；其他版本和语言需另行验证。
    let lists: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|node| is_messages_list(node) && snapshot.is_visible(node))
        .collect();
    let list = match lists.as_slice() {
        [] => return Err(ReadError::NoCurrentConversation),
        [list] => *list,
        _ => return Err(ReadError::AmbiguousConversation),
    };
    let frame = snapshot
        .frame_of(list)
        .ok_or(ReadError::NoCurrentConversation)?;
    // 当前实测布局中，聊天编辑框名称等于会话名；搜索框也实现 EditableText，必须排除。
    // 编辑框、消息列表和同名标题还必须处于同一 frame，不能跨窗口拼凑出一个会话。
    let editors: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|node| {
            node.role == "text"
                && !node.name.is_empty()
                && !["搜索", "Search"].contains(&node.name.as_str())
                && !node.name_truncated
                && node
                    .interfaces
                    .iter()
                    .any(|interface| interface == "org.a11y.atspi.EditableText")
                && snapshot.is_visible(node)
                && snapshot.frame_of(node) == Some(frame)
        })
        .collect();
    let editor = match editors.as_slice() {
        [] => return Err(ReadError::NoCurrentConversation),
        [editor] => *editor,
        _ => return Err(ReadError::AmbiguousConversation),
    };
    let has_title = snapshot.nodes.iter().any(|node| {
        node.role == "label"
            && node.name == editor.name
            && !node.name_truncated
            && snapshot.is_visible(node)
            && snapshot.frame_of(node) == Some(frame)
    });
    if !has_title {
        return Err(ReadError::NoCurrentConversation);
    }

    Ok(CurrentConversation { list, editor })
}
