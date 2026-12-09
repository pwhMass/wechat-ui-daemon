// SPDX-License-Identifier: MIT
//! Notification metadata is decoded only in the diagnostic TRACE mode.
use crate::{
    telemetry,
    ui::invalidation::{Change, Invalidation},
};
use atspi::{
    ObjectRefOwned,
    events::{EventBodyBorrowed, EventBodyQtBorrowed},
    zbus::Message,
};

pub(in crate::ui::accessibility::session) fn source_regions(
    captured: &crate::ui::accessibility::capture::Captured,
) -> Vec<((String, String), &'static str)> {
    let snapshot = &captured.snapshot;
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
        add(&captured.objects[n.id], area);
        let child_area = match area {
            "editor" => Some("editor_child"),
            "messages" => Some("message_row"),
            "sidebar" => Some("sidebar_row"),
            _ => None,
        };
        if let Some(child_area) = child_area {
            for child in &captured.children[n.id] {
                add(child, child_area);
            }
        }
    }
    regions
}

pub(super) fn signal_cause(message: &Message, state: &Invalidation) -> Change<'static> {
    let header = message.header();
    let name = header.member().map_or("unknown", |v| v.as_str());
    const SIGNALS: &[&str] = &[
        "StateChanged",
        "PropertyChange",
        "ChildrenChanged",
        "TextChanged",
        "TextCaretMoved",
        "TextSelectionChanged",
        "TextBoundsChanged",
        "TextAttributesChanged",
        "BoundsChanged",
        "VisibleDataChanged",
        "SelectionChanged",
        "ModelChanged",
        "ActiveDescendantChanged",
        "Announcement",
        "AttributesChanged",
        "LinkSelected",
        "RowInserted",
        "RowReordered",
        "RowDeleted",
        "ColumnInserted",
        "ColumnReordered",
        "ColumnDeleted",
        "Focus",
        "Create",
        "Destroy",
        "Activate",
        "Deactivate",
        "Raise",
        "Lower",
        "Move",
        "Resize",
        "Shade",
        "Unshade",
        "Minimize",
        "Maximize",
        "Restore",
        "Reparent",
        "Close",
        "AddAccessible",
        "RemoveAccessible",
    ];
    let signal = SIGNALS
        .iter()
        .copied()
        .find(|s| *s == name)
        .unwrap_or("other");
    let interface = match header.interface().map(|v| v.as_str()) {
        Some("org.a11y.atspi.Event.Object") => "Object",
        Some("org.a11y.atspi.Event.Window") => "Window",
        Some("org.a11y.atspi.Event.Focus") => "Focus",
        Some("org.a11y.atspi.Event.Document") => "Document",
        Some("org.a11y.atspi.Cache") => "Cache",
        _ => "other",
    };
    let body = message.body();
    // Only the event's kind field is inspected. Text/value payloads are never logged.
    let detail = body
        .deserialize::<EventBodyQtBorrowed<'_>>()
        .map(|b| safe_detail(b.kind))
        .or_else(|_| {
            body.deserialize::<EventBodyBorrowed<'_>>()
                .map(|b| safe_detail(b.kind))
        })
        .unwrap_or("unparsed");
    let identity = header.sender().zip(header.path());
    Change {
        source: "atspi",
        interface,
        signal,
        detail,
        region: identity.map_or("unknown", |(s, p)| {
            state.event_region(s.as_str(), p.as_str())
        }),
        object_id: identity.map(|(s, p)| telemetry::object_fingerprint(s.as_str(), p.as_str())),
        ..Change::default()
    }
}
pub(super) fn safe_detail(detail: &str) -> &'static str {
    // Fixed protocol vocabulary prevents accidental disclosure by nonstandard signals.
    const KNOWN: &[&str] = &[
        "",
        "insert",
        "delete",
        "add",
        "remove",
        "focused",
        "showing",
        "visible",
        "enabled",
        "sensitive",
        "editable",
        "defunct",
        "selected",
        "active",
        "busy",
        "checked",
        "expanded",
        "expandable",
        "pressed",
        "read-only",
        "accessible-name",
        "accessible-description",
        "accessible-parent",
        "accessible-role",
        "accessible-value",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|v| *v == detail)
        .unwrap_or("other")
}
