// SPDX-License-Identifier: MIT
//! Region membership follows the existing locator graph, including unsampled row references.
use atspi::ObjectRefOwned;

pub(in crate::ui::accessibility::session) fn source_regions(
    captured: &crate::ui::accessibility::capture::Captured,
) -> Vec<((String, String), &'static str)> {
    classify(&captured.snapshot, &captured.objects, &captured.children)
}

fn classify(
    snapshot: &crate::model::UiSnapshot,
    objects: &[ObjectRefOwned],
    children: &[Vec<ObjectRefOwned>],
) -> Vec<((String, String), &'static str)> {
    let chat = crate::wechat::current_conversation(snapshot).ok();
    let editor = chat.as_ref().map(|c| c.editor.id);
    let messages = chat.as_ref().map(|c| c.list.id);
    let sidebar = crate::wechat::navigation::sidebar(snapshot)
        .ok()
        .map(|n| n.id);
    let send_buttons = crate::send::regions::Regions::new(snapshot)
        .map(|r| r.buttons)
        .unwrap_or_default();
    let mut areas = Vec::new();
    let mut regions = Vec::new();
    let mut add = |reference: &ObjectRefOwned, area| {
        if let Some(sender) = reference.name_as_str() {
            regions.push(((sender.into(), reference.path_as_str().into()), area));
        }
    };
    for n in &snapshot.nodes {
        let inherited = n.parent.and_then(|id| areas.get(id)).copied();
        let area = if Some(n.id) == editor {
            "editor"
        } else if Some(n.id) == messages {
            "messages"
        } else if Some(n.id) == sidebar {
            "sidebar"
        } else if matches!(inherited, Some("editor" | "editor_child")) {
            "editor_child"
        } else if matches!(inherited, Some("messages" | "message_row")) {
            "message_row"
        } else if matches!(inherited, Some("sidebar" | "sidebar_row")) {
            "sidebar_row"
        } else if send_buttons.contains(&n.id) {
            "send_button"
        } else if n.role == "text" && ["搜索", "Search"].contains(&n.name.as_str()) {
            "search"
        } else if n.role == "application" {
            "application_root"
        } else if n.role == "frame" {
            "window"
        } else if n.role == "label" && chat.as_ref().is_some_and(|c| c.editor.name == n.name) {
            "chat_title"
        } else if n.role == "button" {
            "other_button"
        } else if n.role == "label" {
            "other_label"
        } else {
            "other_known"
        };
        areas.push(area);
        add(&objects[n.id], area);
        let child_area = match area {
            "editor" => Some("editor_child"),
            "messages" => Some("message_row"),
            "sidebar" => Some("sidebar_row"),
            _ => None,
        };
        if let Some(child_area) = child_area {
            for child in &children[n.id] {
                add(child, child_area);
            }
        }
    }
    regions
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn buttons_inside_messages_and_unsampled_rows_keep_message_membership() {
        let mut snapshot: crate::model::UiSnapshot = serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/visible-friend.json"
        ))
        .unwrap();
        let chat = crate::wechat::current_conversation(&snapshot).unwrap();
        let messages = chat.list.id;
        let mut button = chat.editor.clone();
        button.id = snapshot.nodes.len();
        button.parent = Some(messages);
        button.role = "button".into();
        snapshot.nodes.push(button);
        let other = ObjectRefOwned::from_static_str_unchecked(":1.5", "/other");
        let child = ObjectRefOwned::from_static_str_unchecked(":1.5", "/message_button");
        let unsampled = ObjectRefOwned::from_static_str_unchecked(":1.5", "/unsampled");
        let mut objects = vec![other; snapshot.nodes.len()];
        *objects.last_mut().unwrap() = child.clone();
        let mut children = vec![Vec::new(); snapshot.nodes.len()];
        children[messages] = vec![child, unsampled];
        let entries = classify(&snapshot, &objects, &children);
        for path in ["/message_button", "/unsampled"] {
            assert!(entries.iter().any(|((sender, p), area)| sender == ":1.5"
                && p == path
                && *area == "message_row"));
            assert!(
                !entries
                    .iter()
                    .any(|((_, p), area)| p == path && *area == "other_button")
            );
        }
    }
}
