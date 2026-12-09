// SPDX-License-Identifier: MIT
use crate::{
    error::ReadError,
    telemetry,
    ui::invalidation::{EditorTextChange, Invalidation, trace_enabled},
};
use atspi::{
    ObjectRefOwned,
    events::{EventBodyBorrowed, EventBodyQtBorrowed},
    proxy::registry::RegistryProxy,
    zbus::{Connection, MatchRule, Message, MessageStream, message::Type},
};
use futures_lite::StreamExt;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};
use tokio::sync::oneshot;

mod regions;
mod trace;
pub(super) use regions::source_regions;
use trace::signal_cause;

pub(super) struct EventWatch {
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl EventWatch {
    pub(super) async fn start(
        bus: &Connection,
        root: &ObjectRefOwned,
        state: Arc<Invalidation>,
    ) -> Result<Self, ReadError> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(
                root.name()
                    .ok_or(ReadError::AccessibilityUnavailable)?
                    .as_str(),
            )
            .map_err(|_| ReadError::AccessibilityUnavailable)?
            .build();
        let mut stream = MessageStream::for_match_rule(rule, bus, Some(4096))
            .await
            .map_err(|_| ReadError::AccessibilityUnavailable)?;
        let registry = RegistryProxy::new(bus)
            .await
            .map_err(|_| ReadError::AccessibilityUnavailable)?;
        // 当前 Ubuntu Registry 使用 RegisterEvent(s)。不兼容的版本降级为完整采集，
        // 不把“只添加 D-Bus match、没有成功注册”伪报成健康的事件监听。
        let mut registered = Vec::new();
        for event in ["object", "window", "focus"] {
            if telemetry::bus_call(
                "registry",
                "Registry.RegisterEvent",
                registry.register_event(event),
            )
            .await
            .is_err()
            {
                for event in registered {
                    let _ = telemetry::bus_call(
                        "registry",
                        "Registry.DeregisterEvent",
                        registry.deregister_event(event),
                    )
                    .await;
                }
                return Err(ReadError::AccessibilityUnavailable);
            }
            registered.push(event);
        }
        let registry_bus = bus.clone();
        let root = root.clone();
        let (stop, mut stopped) = oneshot::channel();
        state.events_healthy.store(true, Ordering::Release);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _=&mut stopped=>break,
                    message=stream.next()=>match message {
                        Some(Ok(message))=> {
                            let header=message.header();
                            if header.interface().is_some_and(|i|i.as_str().starts_with("org.a11y.atspi.Event.") || i.as_str()=="org.a11y.atspi.Cache") {
                                if login_hint(&message, &state, &root) { state.login_hint(); }
                                if state.has_search_waiters() && search_update(&message) {
                                    state.notify_search_update();
                                }
                                if changes_window(&message, &root) {
                                    if trace_enabled() {
                                        state.window_changed_from("atspi.window_structure", None, signal_cause(&message, &state));
                                    } else { state.window_changed_because("atspi.window_structure", None); }
                                } else {
                                    let dirty = invalidates_messages(&message, &state);
                                    if trace_enabled() {
                                        let cause = signal_cause(&message, &state);
                                        if dirty { state.changed_by(cause); } else { state.trace_ignored(cause); }
                                    } else if dirty { state.changed(); }
                                }
                                if starts_window(&message, &root) && let Some(signal) = &state.startup {
                                    signal.request();
                                }
                                if state.has_media_waiters()
                                    && let Some(insertion) = editor_text_change(&message, "insert")
                                {
                                    state.notify_media_insert(insertion);
                                }
                                if state.has_send_waiters()
                                    && let Some(deletion) = editor_deletion(&message)
                                {
                                    state.notify_send_update(deletion);
                                }
                            }
                        }
                        // 流错误/关闭包含不可恢复的缺口，重建前禁止使用定位缓存。
                        Some(Err(_))|None=>break,
                    }
                }
            }
            state.event_lost();
            if let Ok(registry) = RegistryProxy::new(&registry_bus).await {
                for event in registered {
                    let _ = registry.deregister_event(event).await;
                }
            }
        });
        Ok(Self {
            stop: Some(stop),
            task: Some(task),
        })
    }
    pub(super) async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

// A hint revokes action leases immediately, but only the serial worker decides
// whether the UI has actually logged out. Editor text and chat-row churn do not
// add status queries to the successful read/write path.
fn login_hint(message: &Message, state: &Invalidation, root: &ObjectRefOwned) -> bool {
    let h = message.header();
    let region = h.sender().zip(h.path()).map_or("unknown", |(s, p)| {
        state.event_region(s.as_str(), p.as_str())
    });
    if h.interface()
        .is_some_and(|i| i.as_str() == "org.a11y.atspi.Event.Window")
    {
        return (region == "window" && changes_window(message, root))
            || (state.login.awaiting_main() && h.member().is_some_and(|m| m.as_str() == "Create"));
    }
    if !h
        .interface()
        .is_some_and(|i| i.as_str() == "org.a11y.atspi.Event.Object")
    {
        return false;
    }
    if h.member().is_some_and(|m| m.as_str() == "ChildrenChanged")
        && h.path().is_some_and(|p| p.as_str() == root.path_as_str())
    {
        return kind_matches(message, |kind| {
            kind == "remove" || (kind == "add" && state.login.awaiting_main())
        });
    }
    if region == "unknown"
        && state.login.awaiting_main()
        && h.member().is_some_and(|m| m.as_str() == "StateChanged")
    {
        let body = message.body();
        let appears = |kind: &str, value: i32| matches!(kind, "showing" | "visible") && value != 0;
        return body
            .deserialize::<EventBodyQtBorrowed<'_>>()
            .map(|b| appears(b.kind, b.detail1))
            .or_else(|_| {
                body.deserialize::<EventBodyBorrowed<'_>>()
                    .map(|b| appears(b.kind, b.detail1))
            })
            .unwrap_or(false);
    }
    if !matches!(region, "search" | "sidebar" | "window") {
        return false;
    }
    match h.member().map(|m| m.as_str()) {
        Some("PropertyChange") => kind_matches(message, |k| {
            matches!(
                k,
                "accessible-name" | "accessible-parent" | "accessible-role"
            )
        }),
        Some("StateChanged") => {
            let body = message.body();
            let matches = |kind: &str, value: i32| {
                (matches!(kind, "showing" | "visible") && value == 0)
                    || (kind == "defunct" && value != 0)
            };
            body.deserialize::<EventBodyQtBorrowed<'_>>()
                .map(|b| matches(b.kind, b.detail1))
                .or_else(|_| {
                    body.deserialize::<EventBodyBorrowed<'_>>()
                        .map(|b| matches(b.kind, b.detail1))
                })
                .unwrap_or(false)
        }
        _ => false,
    }
}

// Only showing changes from known non-message controls are suppressed. Names,
// structure, defunct states and all unknown/message sources remain conservative.
fn invalidates_messages(message: &Message, state: &Invalidation) -> bool {
    let header = message.header();
    let interface = header.interface().map(|v| v.as_str());
    if interface == Some("org.a11y.atspi.Event.Focus") {
        return false;
    }
    if interface != Some("org.a11y.atspi.Event.Object") {
        return true;
    }
    let region = header
        .sender()
        .zip(header.path())
        .map_or("unknown", |(s, p)| {
            state.event_region(s.as_str(), p.as_str())
        });
    let member = header.member().map(|v| v.as_str());
    if member == Some("StateChanged") && matches!(region, "other_button" | "other_known") {
        return !kind_matches(message, |kind| kind == "showing");
    }
    if region != "editor" {
        return true;
    }
    match member {
        Some("TextChanged" | "TextCaretMoved" | "TextSelectionChanged") => false,
        Some("StateChanged") => !kind_matches(message, |kind| {
            matches!(kind, "focused" | "showing" | "visible")
        }),
        _ => true,
    }
}

fn kind_matches(message: &Message, matches: impl Fn(&str) -> bool) -> bool {
    let body = message.body();
    body.deserialize::<EventBodyQtBorrowed<'_>>()
        .map(|b| matches(b.kind))
        .or_else(|_| {
            body.deserialize::<EventBodyBorrowed<'_>>()
                .map(|b| matches(b.kind))
        })
        .unwrap_or(false)
}

// Result rows are reused and their membership is unknown before the first local
// sample. Only while a search is active, coalesce these same-application hints.
// Consumers must check the current query, grouping and live target themselves.
fn search_update(message: &Message) -> bool {
    let header = message.header();
    if !header
        .interface()
        .is_some_and(|i| i.as_str() == "org.a11y.atspi.Event.Object")
    {
        return false;
    }
    match header.member().map(|m| m.as_str()) {
        Some("PropertyChange") => kind_matches(message, |k| k == "accessible-name"),
        Some("StateChanged") => {
            kind_matches(message, |k| matches!(k, "showing" | "visible" | "busy"))
        }
        Some("ChildrenChanged" | "VisibleDataChanged" | "ModelChanged") => true,
        _ => false,
    }
}

fn changes_window(message: &Message, root: &ObjectRefOwned) -> bool {
    let header = message.header();
    match (
        header.interface().map(|value| value.as_str()),
        header.member().map(|value| value.as_str()),
    ) {
        (Some("org.a11y.atspi.Event.Object"), Some("ChildrenChanged")) => header
            .path()
            .is_some_and(|path| path.as_str() == root.path_as_str()),
        (Some("org.a11y.atspi.Event.Window"), Some(member)) => matches!(
            member,
            "Create"
                | "Destroy"
                | "Close"
                | "Resize"
                | "Move"
                | "Minimize"
                | "Restore"
                | "Maximize"
        ),
        _ => false,
    }
}

fn starts_window(message: &Message, root: &ObjectRefOwned) -> bool {
    let header = message.header();
    matches!(
        (
            header.interface().map(|v| v.as_str()),
            header.member().map(|v| v.as_str())
        ),
        (Some("org.a11y.atspi.Event.Window"), Some("Create"))
    ) || (header
        .interface()
        .is_some_and(|v| v.as_str() == "org.a11y.atspi.Event.Object")
        && header
            .member()
            .is_some_and(|v| v.as_str() == "ChildrenChanged")
        && header
            .path()
            .is_some_and(|v| v.as_str() == root.path_as_str()))
}

fn editor_deletion(message: &Message) -> Option<EditorTextChange> {
    editor_text_change(message, "delete")
}

fn editor_text_change(message: &Message, expected_kind: &str) -> Option<EditorTextChange> {
    let received_at = Instant::now();
    let header = message.header();
    if !header
        .interface()
        .is_some_and(|name| name.as_str() == "org.a11y.atspi.Event.Object")
        || !header
            .member()
            .is_some_and(|name| name.as_str() == "TextChanged")
    {
        return None;
    }
    // Qt 与标准 AT-SPI 的签名最后一项不同。仅记录对象身份和删除范围。
    let body = message.body();
    let (kind, offset, length) = body
        .deserialize::<EventBodyQtBorrowed<'_>>()
        .map(|event| (event.kind, event.detail1, event.detail2))
        .or_else(|_| {
            body.deserialize::<EventBodyBorrowed<'_>>()
                .map(|event| (event.kind, event.detail1, event.detail2))
        })
        .ok()?;
    if kind != expected_kind {
        return None;
    }
    Some(EditorTextChange {
        sender: header.sender()?.as_str().to_owned(),
        path: header.path()?.as_str().to_owned(),
        offset,
        length,
        received_at,
    })
}

impl Drop for EventWatch {
    fn drop(&mut self) {
        // 即使上层请求 future 被取消，task 仍自行注销；它只接收通知，没有延迟 UI 动作。
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::trace::safe_detail;
    use super::*;
    use atspi::events::{EventBodyOwned, EventBodyQtOwned};

    #[test]
    fn search_hints_accept_result_changes_but_not_editor_text_or_focus_noise() {
        for (member, kind, expected) in [
            ("PropertyChange", "accessible-name", true),
            ("StateChanged", "showing", true),
            ("StateChanged", "busy", true),
            ("ChildrenChanged", "add", true),
            ("VisibleDataChanged", "", true),
            ("ModelChanged", "", true),
            ("TextChanged", "insert", false),
            ("StateChanged", "enabled", false),
            ("StateChanged", "focused", false),
        ] {
            let mut qt = EventBodyQtOwned::default();
            qt.kind = kind.into();
            let mut standard = EventBodyOwned::default();
            standard.kind = kind.into();
            let signal =
                || Message::signal("/result", "org.a11y.atspi.Event.Object", member).unwrap();
            for message in [
                signal().build(&qt).unwrap(),
                signal().build(&standard).unwrap(),
            ] {
                assert_eq!(search_update(&message), expected, "{member} {kind}");
            }
        }
    }

    #[test]
    fn showing_filter_is_limited_to_known_non_message_controls() {
        for region in [
            "other_button",
            "other_known",
            "messages",
            "message_row",
            "sidebar",
            "sidebar_row",
            "editor_child",
            "window",
            "application_root",
            "chat_title",
            "search",
            "other_label",
            "unknown",
        ] {
            let state = Invalidation::default();
            if region != "unknown" {
                state.bind_regions(vec![((":1.5".into(), "/source".into()), region)]);
            }
            for value in [0, 1] {
                for (member, kind) in [
                    ("StateChanged", "showing"),
                    ("StateChanged", "visible"),
                    ("StateChanged", "defunct"),
                    ("StateChanged", "enabled"),
                    ("PropertyChange", "accessible-name"),
                    ("ChildrenChanged", "add"),
                ] {
                    let mut qt = EventBodyQtOwned::default();
                    qt.kind = kind.into();
                    qt.detail1 = value;
                    let mut standard = EventBodyOwned::default();
                    standard.kind = kind.into();
                    standard.detail1 = value;
                    let signal = || {
                        Message::signal("/source", "org.a11y.atspi.Event.Object", member)
                            .unwrap()
                            .sender(":1.5")
                            .unwrap()
                    };
                    let dirty = !(matches!(region, "other_button" | "other_known")
                        && member == "StateChanged"
                        && kind == "showing");
                    for message in [
                        signal().build(&qt).unwrap(),
                        signal().build(&standard).unwrap(),
                    ] {
                        assert_eq!(
                            invalidates_messages(&message, &state),
                            dirty,
                            "{region} {member} {kind} {value}"
                        );
                    }
                }
            }
            let malformed =
                Message::signal("/source", "org.a11y.atspi.Event.Object", "StateChanged")
                    .unwrap()
                    .sender(":1.5")
                    .unwrap()
                    .build(&())
                    .unwrap();
            assert!(invalidates_messages(&malformed, &state));
        }
    }

    #[test]
    fn login_hints_ignore_text_rows_and_transient_popup_creation() {
        let root = ObjectRefOwned::from_static_str_unchecked(":1.5", "/app");
        let state = Invalidation::default();
        state.login.observe(crate::login::LoginState::LoggedIn, 0);
        state.bind_regions(
            [
                ("/window", "window"),
                ("/search", "search"),
                ("/sidebar", "sidebar"),
                ("/row", "sidebar_row"),
                ("/editor", "editor"),
            ]
            .into_iter()
            .map(|(p, r)| ((":1.5".into(), p.into()), r))
            .collect(),
        );
        for (path, interface, member, kind, value, expected) in [
            ("/editor", "Object", "TextChanged", "delete", 30, false),
            (
                "/row",
                "Object",
                "PropertyChange",
                "accessible-name",
                0,
                false,
            ),
            ("/search", "Object", "StateChanged", "focused", 1, false),
            ("/search", "Object", "StateChanged", "visible", 0, true),
            ("/sidebar", "Object", "StateChanged", "defunct", 1, true),
            ("/window", "Window", "Resize", "", 0, true),
            ("/popup", "Window", "Create", "", 0, false),
            ("/app", "Object", "ChildrenChanged", "add", 0, false),
            ("/app", "Object", "ChildrenChanged", "remove", 0, true),
        ] {
            let mut qt = EventBodyQtOwned::default();
            qt.kind = kind.into();
            qt.detail1 = value;
            let mut standard = EventBodyOwned::default();
            standard.kind = kind.into();
            standard.detail1 = value;
            let signal = || {
                Message::signal(path, format!("org.a11y.atspi.Event.{interface}"), member)
                    .unwrap()
                    .sender(":1.5")
                    .unwrap()
            };
            for m in [
                signal().build(&qt).unwrap(),
                signal().build(&standard).unwrap(),
            ] {
                assert_eq!(
                    login_hint(&m, &state, &root),
                    expected,
                    "{path} {member} {kind}"
                );
            }
        }
    }

    #[test]
    fn newly_shown_controls_can_recover_after_old_login_bindings_are_gone() {
        let root = ObjectRefOwned::from_static_str_unchecked(":1.5", "/app");
        let state = Invalidation::default();
        state
            .login
            .observe(crate::login::LoginState::LoginRequired, 0);
        let mut body = EventBodyQtOwned::default();
        body.kind = "showing".into();
        body.detail1 = 1;
        let message = Message::signal(
            "/new_control",
            "org.a11y.atspi.Event.Object",
            "StateChanged",
        )
        .unwrap()
        .sender(":1.5")
        .unwrap()
        .build(&body)
        .unwrap();
        assert!(login_hint(&message, &state, &root));
        state.login.observe(crate::login::LoginState::LoggedIn, 0);
        assert!(!login_hint(&message, &state, &root));
    }

    #[test]
    fn source_membership_is_replaced_and_owned_by_the_sender() {
        let state = Invalidation::default();
        let mut body = EventBodyQtOwned::default();
        body.kind = "showing".into();
        let signal = |sender| {
            Message::signal("/source", "org.a11y.atspi.Event.Object", "StateChanged")
                .unwrap()
                .sender(sender)
                .unwrap()
                .build(&body)
                .unwrap()
        };
        state.bind_regions(vec![((":1.5".into(), "/source".into()), "other_button")]);
        assert!(!invalidates_messages(&signal(":1.5"), &state));
        assert!(invalidates_messages(&signal(":1.6"), &state));
        state.bind_regions(vec![((":1.5".into(), "/source".into()), "message_row")]);
        assert!(invalidates_messages(&signal(":1.5"), &state));
        state.bind_regions(vec![]);
        assert!(invalidates_messages(&signal(":1.5"), &state));
    }

    #[test]
    fn diagnostic_metadata_excludes_nonstandard_payload_text() {
        let state = Invalidation::default();
        state.bind_editor(":1.5", "/editor");
        state.bind_regions(vec![((":1.5".into(), "/row".into()), "message_row")]);
        assert_eq!(state.event_region(":1.5", "/editor"), "editor");
        assert_eq!(state.event_region(":1.5", "/row"), "message_row");
        assert_eq!(state.event_region(":1.6", "/row"), "unknown");
        assert_eq!(safe_detail("private text"), "other");
        let mut body = EventBodyQtOwned::default();
        body.kind = "private text".into();
        let signal = Message::signal("/row", "org.a11y.atspi.Event.Object", "TextChanged")
            .unwrap()
            .sender(":1.5")
            .unwrap()
            .build(&body)
            .unwrap();
        let cause = signal_cause(&signal, &state);
        assert_eq!(cause.signal, "TextChanged");
        assert_eq!(cause.detail, "other");
        assert_eq!(cause.region, "message_row");
        assert_eq!(
            cause.object_id,
            Some(telemetry::object_fingerprint(":1.5", "/row"))
        );
    }

    #[test]
    fn only_known_editor_events_leave_the_message_cache_valid() {
        let state = Invalidation::default();
        state.bind_editor(":1.5", "/editor");
        for (sender, path, member, kind, dirty) in [
            (":1.5", "/editor", "TextChanged", "insert", false),
            (":1.5", "/editor", "TextChanged", "delete", false),
            (":1.5", "/message", "TextChanged", "insert", true),
            (":1.6", "/editor", "TextChanged", "insert", true),
            (":1.5", "/editor", "PropertyChange", "accessible-name", true),
            (":1.5", "/editor", "StateChanged", "showing", false),
            (":1.5", "/editor", "StateChanged", "defunct", true),
            (":1.5", "/message", "StateChanged", "showing", true),
        ] {
            let mut body = EventBodyQtOwned::default();
            body.kind = kind.into();
            let message = Message::signal(path, "org.a11y.atspi.Event.Object", member)
                .unwrap()
                .sender(sender)
                .unwrap()
                .build(&body)
                .unwrap();
            assert_eq!(
                invalidates_messages(&message, &state),
                dirty,
                "{path} {member} {kind}"
            );
        }
    }

    #[test]
    fn normal_draft_and_focus_notifications_preserve_the_window_observation() {
        let root = ObjectRefOwned::from_static_str_unchecked(":1.5", "/app");
        for (path, interface, member, expected) in [
            (
                "/app",
                "org.a11y.atspi.Event.Object",
                "ChildrenChanged",
                true,
            ),
            (
                "/editor",
                "org.a11y.atspi.Event.Object",
                "ChildrenChanged",
                false,
            ),
            (
                "/editor",
                "org.a11y.atspi.Event.Object",
                "TextChanged",
                false,
            ),
            ("/window", "org.a11y.atspi.Event.Window", "Activate", false),
            ("/window", "org.a11y.atspi.Event.Window", "Create", true),
            ("/window", "org.a11y.atspi.Event.Window", "Destroy", true),
        ] {
            let message = Message::signal(path, interface, member)
                .unwrap()
                .build(&())
                .unwrap();
            assert_eq!(changes_window(&message, &root), expected);
            assert_eq!(
                starts_window(&message, &root),
                (path == "/app" && member == "ChildrenChanged")
                    || (interface == "org.a11y.atspi.Event.Window" && member == "Create")
            );
        }
    }

    #[test]
    fn qt_and_standard_signals_keep_the_editor_and_deleted_range() {
        for (member, detail, expected) in [
            ("StateChanged", "showing", false),
            ("StateChanged", "selected", false),
            ("TextChanged", "delete", true),
            ("TextChanged", "insert", false),
            ("PropertyChange", "accessible-name", false),
        ] {
            let signal = || {
                Message::signal("/editor", "org.a11y.atspi.Event.Object", member)
                    .unwrap()
                    .sender(":1.5")
                    .unwrap()
            };
            let mut qt = EventBodyQtOwned::default();
            qt.kind = detail.into();
            qt.detail2 = 14;
            let mut standard = EventBodyOwned::default();
            standard.kind = detail.into();
            standard.detail2 = 14;
            for signal in [
                signal().build(&qt).unwrap(),
                signal().build(&standard).unwrap(),
            ] {
                let deletion = editor_deletion(&signal);
                assert_eq!(deletion.is_some(), expected);
                let insertion = editor_text_change(&signal, "insert");
                assert_eq!(
                    insertion.is_some(),
                    member == "TextChanged" && detail == "insert"
                );
                if let Some(deletion) = deletion {
                    assert_eq!(deletion.sender, ":1.5");
                    assert_eq!(deletion.path, "/editor");
                    assert_eq!(deletion.offset, 0);
                    assert_eq!(deletion.length, 14);
                }
            }
        }
    }
}
