// SPDX-License-Identifier: MIT

use super::{
    ConversationTarget, CurrentConversation, current_conversation, read_conversation,
    validate_limit,
};
use crate::{
    error::ReadError,
    login::{self, LoginState},
    model::{CurrentMessages, Rect, UiSnapshot},
    ui::Target,
};

pub(crate) struct Selection {
    pub title: String,
    pub control: Target,
}

impl Selection {
    pub fn same_location(&self, other: &Self) -> bool {
        // control.name 只保存标题，不包含可随新消息变化的行预览。
        self.title == other.title && self.control == other.control
    }
}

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
        _ => return Err(ReadError::WechatNotLoggedIn),
    }
    let lists: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| {
            n.role == "list"
                && ["会话", "Chats"].contains(&n.name.as_str())
                && snapshot.is_visible(n)
                && !n.name_truncated
        })
        .collect();
    let list = match lists.as_slice() {
        [list] => *list,
        _ => return Err(ReadError::AmbiguousConversation),
    };
    let frame = snapshot
        .frame_of(list)
        .and_then(|id| snapshot.node(id))
        .ok_or(ReadError::ConversationChanged)?;
    // 微信把标题、预览和时间合并为同一行控件的名称；只用第一行做精确匹配，
    // 防止预览中提到目标名称、或另一个名称包含目标子串时选错会话。
    let matches: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| {
            n.parent == Some(list.id)
                && n.role == "list item"
                && snapshot.is_visible(n)
                && matches_title(requested, title(&n.name))
        })
        .collect();
    // 先判断同名，再判断能否点击；不能先剔除部分裁切的同名行，就认定剩下的目标唯一。
    let row = match matches.as_slice() {
        [] => return Err(ReadError::TargetNotFound),
        [row] => *row,
        _ => return Err(ReadError::AmbiguousTarget),
    };
    if row.name_truncated {
        return Err(ReadError::TargetNotVisible);
    }
    let bounds = row.bounds.ok_or(ReadError::TargetNotVisible)?;
    let mut ancestor = Some(row);
    // SHOWING/VISIBLE 和矩形有面积，并不保证整行都在滚动视口内。
    // 操作要求整行位于所有祖先矩形内，避免点击落到裁切区域或邻接控件上。
    // 前面的 is_visible 已确认父链有效且无环，这里再检查裁切和启用状态。
    while let Some(node) = ancestor {
        if node.role != "application"
            && (!node.state.enabled || !node.bounds.is_some_and(|clip| contains(clip, bounds)))
        {
            return Err(ReadError::TargetNotVisible);
        }
        ancestor = node.parent.and_then(|id| snapshot.node(id));
    }
    let title = title(&row.name).to_owned();
    Ok(Selection {
        control: Target {
            frame: frame.bounds.ok_or(ReadError::ConversationChanged)?,
            frame_name: frame.name.clone(),
            bounds,
            name: title.clone(),
        },
        title,
    })
}

fn title(name: &str) -> &str {
    name.split('\n').next().unwrap_or("")
}

fn matches_title(target: &ConversationTarget, title: &str) -> bool {
    match target {
        ConversationTarget::FileTransfer {} => ["文件传输助手", "File Transfer"].contains(&title),
        ConversationTarget::Name { name } => name == title,
    }
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.has_area()
        && inner.has_area()
        && inner.x >= outer.x
        && inner.y >= outer.y
        && i64::from(inner.x) + i64::from(inner.width)
            <= i64::from(outer.x) + i64::from(outer.width)
        && i64::from(inner.y) + i64::from(inner.height)
            <= i64::from(outer.y) + i64::from(outer.height)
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
    use crate::model::{CaptureIssue, UiNode, UiState};

    #[test]
    fn captured_friend_and_group_layouts_bind_selection_to_the_message_area() {
        // 来自真实中文客户端的脱敏布局，保留容器层级和裁切边界，防止只在手造平铺树上通过。
        for (json, name, count) in [
            (
                include_str!("../../tests/fixtures/visible-friend.json"),
                "示例好友",
                5,
            ),
            (
                include_str!("../../tests/fixtures/visible-group.json"),
                "示例群聊",
                3,
            ),
        ] {
            let snapshot: UiSnapshot = serde_json::from_str(json).unwrap();
            let target = ConversationTarget::Name { name: name.into() };
            let selected = select(&snapshot, &target).unwrap();
            let messages = read_selected(&snapshot, &selected, 20).unwrap();
            assert_eq!(messages.chat, name);
            assert_eq!(messages.scope, "visible");
            assert_eq!(messages.items.len(), count);
            let tail = read_selected(&snapshot, &selected, 2).unwrap();
            assert!(tail.limited);
            assert_eq!(tail.items.len(), 2);
        }
    }

    fn snapshot() -> UiSnapshot {
        let mut s = UiSnapshot {
            pid: 1,
            captured_at_unix_ms: 42,
            elapsed_ms: 1,
            truncated: false,
            issues: vec![],
            nodes: vec![],
            observation: None,
        };
        for (parent, role, name, (x, y, width, height)) in [
            (None, "application", "wechat", (0, 0, 900, 700)),
            (Some(0), "frame", "微信", (0, 0, 900, 700)),
            (Some(1), "text", "搜索", (10, 10, 240, 30)),
            (Some(1), "list", "会话", (10, 50, 240, 600)),
            (
                Some(3),
                "list item",
                "文件传输助手\n预览",
                (10, 50, 240, 60),
            ),
            (
                Some(3),
                "list item",
                "示例会话\n文件传输助手",
                (10, 110, 240, 60),
            ),
            (Some(1), "label", "文件传输助手", (270, 10, 600, 30)),
            (Some(1), "list", "消息", (270, 50, 600, 400)),
            (Some(7), "list item", "合成正文", (270, 50, 600, 60)),
            (Some(1), "text", "文件传输助手", (270, 500, 600, 150)),
        ] {
            s.nodes.push(UiNode {
                id: s.nodes.len(),
                parent,
                role: role.into(),
                name: name.into(),
                name_truncated: false,
                bounds: Some(Rect {
                    x,
                    y,
                    width,
                    height,
                }),
                state: UiState {
                    showing: true,
                    visible: true,
                    enabled: true,
                    editable: role == "text",
                    ..UiState::default()
                },
                interfaces: if role == "text" {
                    vec!["org.a11y.atspi.EditableText".into()]
                } else {
                    vec![]
                },
                text: None,
                text_truncated: false,
            });
        }
        s
    }

    fn error(s: &UiSnapshot, target: &ConversationTarget) -> ReadError {
        select(s, target).err().expect("expected selection to fail")
    }

    #[test]
    fn chinese_exact_title_ignores_preview_and_verifies_open_chat() {
        let s = snapshot();
        let selected = select(&s, &ConversationTarget::FileTransfer {}).unwrap();
        let messages = read_selected(&s, &selected, 20).unwrap();
        assert_eq!(messages.chat, "文件传输助手");
        assert_eq!(messages.items[0].text.as_deref(), Some("合成正文"));
        let named = select(
            &s,
            &ConversationTarget::Name {
                name: "示例会话".into(),
            },
        )
        .unwrap();
        assert_eq!(
            read_selected(&s, &named, 20).unwrap_err(),
            ReadError::ConversationNotOpened
        );
        for name in ["文件", "预览", "示例", "示例会话\n文件传输助手"] {
            assert_eq!(
                error(&s, &ConversationTarget::Name { name: name.into() }),
                ReadError::TargetNotFound
            );
        }
    }

    #[test]
    fn duplicate_titles_are_refused_even_when_one_row_is_clipped() {
        let mut s = snapshot();
        s.nodes[5].name = "文件传输助手\n另一条预览".into();
        s.nodes[5].bounds.as_mut().unwrap().y = 640;
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::AmbiguousTarget
        );
        s.nodes[5].state.showing = false;
        assert!(select(&s, &ConversationTarget::FileTransfer {}).is_ok());
    }

    #[test]
    fn refuses_truncated_disabled_or_clipped_targets() {
        let original = snapshot();
        let mut s = original.clone();
        s.nodes[4].name_truncated = true;
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::TargetNotVisible
        );
        s = original.clone();
        s.nodes[3].state.enabled = false;
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::TargetNotVisible
        );
        s = original.clone();
        s.nodes[4].bounds.as_mut().unwrap().y = 40;
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::TargetNotVisible
        );
        s = original;
        s.nodes[4].state.showing = false;
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::TargetNotFound
        );
    }

    #[test]
    fn refuses_incomplete_unknown_and_ambiguous_pages() {
        let mut s = snapshot();
        s.truncated = true;
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::IncompleteSnapshot
        );
        s.truncated = false;
        s.issues.push(CaptureIssue {
            node: None,
            code: "test".into(),
        });
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::IncompleteSnapshot
        );
        s.issues.clear();
        s.nodes[2].name = "未知搜索框".into();
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::LoginUnknown
        );
        s.nodes[2].name = "搜索".into();
        let mut duplicate = s.nodes[3].clone();
        duplicate.id = s.nodes.len();
        s.nodes.push(duplicate);
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::AmbiguousConversation
        );
    }

    #[test]
    fn movement_is_detected_but_preview_updates_keep_same_location() {
        let mut s = snapshot();
        let selected = select(&s, &ConversationTarget::FileTransfer {}).unwrap();
        s.nodes[4].name = "文件传输助手\n新预览".into();
        assert!(selected.same_location(&select(&s, &ConversationTarget::FileTransfer {}).unwrap()));
        s.nodes[4].bounds.as_mut().unwrap().y += 1;
        assert!(
            !selected.same_location(&select(&s, &ConversationTarget::FileTransfer {}).unwrap())
        );
    }

    #[test]
    fn recognized_login_page_cannot_select_a_chat() {
        let mut s = snapshot();
        s.nodes[2].state.showing = false;
        s.nodes[3].state.showing = false;
        s.nodes[6].role = "button".into();
        s.nodes[6].name = "登录".into();
        s.nodes[9].role = "button".into();
        s.nodes[9].name = "切换账号".into();
        assert_eq!(
            error(&s, &ConversationTarget::FileTransfer {}),
            ReadError::WechatNotLoggedIn
        );
    }

    #[test]
    fn english_ui_is_supported_as_supplementary_regression() {
        let mut s = snapshot();
        for n in &mut s.nodes {
            n.name = match n.name.as_str() {
                "微信" => "Weixin".into(),
                "搜索" => "Search".into(),
                "会话" => "Chats".into(),
                "消息" => "Messages".into(),
                "文件传输助手" => "File Transfer".into(),
                "文件传输助手\n预览" => "File Transfer\nPreview".into(),
                _ => n.name.clone(),
            };
        }
        let selected = select(&s, &ConversationTarget::FileTransfer {}).unwrap();
        assert_eq!(
            read_selected(&s, &selected, 20).unwrap().chat,
            "File Transfer"
        );
    }
}
