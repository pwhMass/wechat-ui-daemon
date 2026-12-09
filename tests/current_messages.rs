// SPDX-License-Identifier: MIT

use wechat_ui_daemon::{
    error::ReadError,
    model::{CaptureIssue, Rect, UiNode, UiSnapshot, UiState},
    wechat::read_current,
};

// 合成数据沿用已实测的层级，不包含真实账号、会话预览或聊天正文。
fn snapshot() -> UiSnapshot {
    let mut snapshot = UiSnapshot {
        pid: 1,
        captured_at_unix_ms: 42,
        elapsed_ms: 1,
        truncated: false,
        issues: vec![],
        nodes: vec![],
        observation: None,
    };
    for (parent, role, name) in [
        (None, "application", "wechat"),
        (Some(0), "frame", "Weixin"),
        (Some(1), "filler", ""),
        (Some(2), "label", "文件传输助手"),
        (Some(2), "list", "消息"),
        (Some(4), "list item", "13:58"),
        (Some(4), "list item", "示例正文"),
        (Some(2), "text", "文件传输助手"),
        (Some(1), "list", "会话"),
        (Some(8), "list item", "其他会话及预览"),
        (Some(1), "text", "搜索"),
    ] {
        let id = snapshot.nodes.len();
        snapshot.nodes.push(UiNode {
            id,
            parent,
            role: role.into(),
            name: name.into(),
            name_truncated: false,
            bounds: Some(Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            }),
            state: UiState {
                showing: true,
                visible: true,
                enabled: true,
                ..UiState::default()
            },
            interfaces: if role == "text" {
                vec![
                    "org.a11y.atspi.Text".into(),
                    "org.a11y.atspi.EditableText".into(),
                ]
            } else {
                vec![]
            },
            text: None,
            text_truncated: false,
        });
    }
    snapshot
}

#[test]
fn reads_message_rows_without_promoting_preview_or_guessing_metadata() {
    let snapshot = snapshot();
    let result = read_current(&snapshot, 20).unwrap();
    assert_eq!(result.chat, "文件传输助手");
    assert_eq!(result.scope, "loaded");
    assert_eq!(result.items.len(), 2);
    assert_eq!(result.items[0].text.as_deref(), Some("13:58"));
    assert_eq!(result.items[1].text.as_deref(), Some("示例正文"));
    assert!(
        result.items.iter().all(|item| item.sender.is_none()
            && item.direction.is_none()
            && item.timestamp.is_none())
    );
}

#[test]
fn includes_offscreen_rows_without_bounds_but_requires_an_open_conversation() {
    let mut snapshot = snapshot();
    snapshot.nodes[5].bounds.as_mut().unwrap().x = 200;
    snapshot.nodes[5].state.showing = false;
    snapshot.nodes[6].bounds = None;
    snapshot.nodes[6].state.visible = false;
    let result = read_current(&snapshot, 20).unwrap();
    assert_eq!(result.items.len(), 2);
    assert!(result.items.iter().all(|item| item.bounds.is_none()));
    snapshot.nodes[6].state.defunct = true;
    assert_eq!(read_current(&snapshot, 20).unwrap().items.len(), 1);
    snapshot.nodes[2].state.showing = false;
    assert_eq!(
        read_current(&snapshot, 20).unwrap_err(),
        ReadError::NoCurrentConversation
    );
}

#[test]
fn refuses_ambiguous_areas_and_mismatched_titles() {
    let mut snapshot = snapshot();
    snapshot.nodes[3].name = "Other".into();
    assert_eq!(
        read_current(&snapshot, 20).unwrap_err(),
        ReadError::NoCurrentConversation
    );
    snapshot.nodes[3].name = "文件传输助手".into();
    let mut second_list = snapshot.nodes[4].clone();
    second_list.id = snapshot.nodes.len();
    snapshot.nodes.push(second_list);
    assert_eq!(
        read_current(&snapshot, 20).unwrap_err(),
        ReadError::AmbiguousConversation
    );
}

#[test]
fn refuses_partial_captures() {
    let mut snapshot = snapshot();
    snapshot.truncated = true;
    assert_eq!(
        read_current(&snapshot, 20).unwrap_err(),
        ReadError::IncompleteSnapshot
    );
    snapshot.truncated = false;
    snapshot.issues.push(CaptureIssue {
        node: Some(4),
        code: "node_read_failed".into(),
    });
    assert_eq!(
        read_current(&snapshot, 20).unwrap_err(),
        ReadError::IncompleteSnapshot
    );
}

#[test]
fn limit_preserves_ui_order_duplicates_and_truncation_flags() {
    let mut snapshot = snapshot();
    let mut repeated = snapshot.nodes[6].clone();
    repeated.id = snapshot.nodes.len();
    repeated.name_truncated = true;
    snapshot.nodes.push(repeated);
    let result = read_current(&snapshot, 2).unwrap();
    assert!(result.limited);
    assert_eq!(result.items[0].text, result.items[1].text);
    assert!(result.items[1].text_truncated);
    assert_eq!(
        read_current(&snapshot, 0).unwrap_err(),
        ReadError::InvalidLimit
    );
    assert_eq!(
        read_current(&snapshot, 101).unwrap_err(),
        ReadError::InvalidLimit
    );
}

#[test]
fn cyclic_or_missing_ancestors_are_not_visible() {
    let mut snapshot = snapshot();
    snapshot.nodes[2].parent = Some(2);
    assert!(!snapshot.is_visible(&snapshot.nodes[6]));
    snapshot.nodes[2].parent = Some(9999);
    assert!(!snapshot.is_visible(&snapshot.nodes[6]));
}

#[test]
fn english_ui_names_remain_supported_as_supplementary_regression() {
    let mut s = snapshot();
    for n in &mut s.nodes {
        n.name = match n.name.as_str() {
            "文件传输助手" => "File Transfer".into(),
            "消息" => "Messages".into(),
            "会话" => "Chats".into(),
            "搜索" => "Search".into(),
            _ => n.name.clone(),
        };
    }
    let messages = read_current(&s, 20).unwrap();
    assert_eq!(messages.chat, "File Transfer");
    assert_eq!(messages.items.len(), 2);
}
