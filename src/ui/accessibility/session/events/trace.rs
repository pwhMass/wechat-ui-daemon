// SPDX-License-Identifier: MIT
//! Notification metadata is decoded only in the diagnostic TRACE mode.
use crate::{
    telemetry,
    ui::invalidation::{Change, Invalidation},
};
use atspi::{
    events::{EventBodyBorrowed, EventBodyQtBorrowed},
    zbus::Message,
};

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
