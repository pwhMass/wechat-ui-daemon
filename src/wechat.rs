// SPDX-License-Identifier: MIT

use crate::{
    error::ReadError,
    model::{CurrentMessages, UiSnapshot, VisibleChatItem},
};

pub fn read_current(snapshot: &UiSnapshot, limit: usize) -> Result<CurrentMessages, ReadError> {
    if !(1..=100).contains(&limit) {
        return Err(ReadError::InvalidLimit);
    }
    if snapshot.truncated || !snapshot.issues.is_empty() {
        return Err(ReadError::IncompleteSnapshot);
    }

    // 中文为主，保留英文别名；其他版本和语言需另行验证。
    let lists: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|node| {
            node.role == "list"
                && ["消息", "Messages"].contains(&node.name.as_str())
                && snapshot.is_visible(node)
        })
        .collect();
    let list = match lists.as_slice() {
        [] => return Err(ReadError::NoCurrentConversation),
        [list] => *list,
        _ => return Err(ReadError::AmbiguousConversation),
    };
    let frame = snapshot
        .frame_of(list)
        .ok_or(ReadError::NoCurrentConversation)?;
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

    let rows: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|node| {
            node.parent == Some(list.id)
                && node.role == "list item"
                && snapshot.is_visible(node)
                && node
                    .bounds
                    .zip(list.bounds)
                    .is_some_and(|(bounds, clip)| bounds.intersects(clip))
        })
        .collect();
    let limited = rows.len() > limit;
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
                bounds: node.bounds,
                sender: None,
                direction: None,
                timestamp: None,
            }
        })
        .collect();

    Ok(CurrentMessages {
        chat: editor.name.clone(),
        scope: "visible",
        captured_at_unix_ms: snapshot.captured_at_unix_ms,
        limited,
        items,
    })
}
