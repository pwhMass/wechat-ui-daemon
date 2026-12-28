// SPDX-License-Identifier: MIT
//! Ephemeral search results are never added to the persistent message index.

use super::super::{
    capture::{Captured, Scope, capture_on},
    object,
};
use crate::{
    error::ReadError,
    login::{self, LoginState},
    model::{UiNode, UiSnapshot},
    telemetry,
    ui::{Target, invalidation::Invalidation},
    wechat::{ConversationTarget, navigation::search},
};
use atspi::{
    ObjectRefOwned, Role,
    proxy::{component::ComponentProxy, editable_text::EditableTextProxy},
    zbus::{Connection, proxy::CacheProperties},
};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};

const BUDGET: Duration = Duration::from_secs(5);
const FALLBACK: Duration = Duration::from_millis(100);
const MAX_SEARCH_NODES: usize = 256;

/// A successful named search binds subsequent serial draft operations. Search
/// popups and their parents expire on close, so no such reference is retained.
#[derive(Default)]
pub(super) struct SearchRegion {
    pub(super) confirmed_target: Option<ConversationTarget>,
}

// Geometry is pinned to the supported 1x Linux client. A result named
// like a heading must never truncate the duplicate scan.
fn trial_boundary(index: usize, name: &str, height: i32) -> Result<bool, ReadError> {
    match (index, height) {
        (0, 32) | (1, 64) => Ok(false),
        (0 | 1, _) => Err(ReadError::AmbiguousTarget),
        (_, 32)
            if matches!(
                name,
                "群聊" | "聊天记录" | "搜索网络结果" | "公众号" | "小程序"
            ) =>
        {
            Ok(true)
        }
        _ if search::heading(name).is_some() => Err(ReadError::AmbiguousTarget),
        _ => Ok(false),
    }
}

// A Features heading only vouches for the very next row. Unknown rows
// consume that evidence, even if their names are not recognized headings.
fn trial_row(after_features: &mut bool, name: &str, query: &str) -> Result<bool, ReadError> {
    let direct = std::mem::replace(after_features, name == "功能");
    if query != "文件传输助手" || name == "File Transfer" || (name == query && !direct) {
        return Err(ReadError::AmbiguousTarget);
    }
    Ok(name == query)
}

// Qt may destroy a popup node between two accessibility reads. Only a
// complete observation with no popup permits editor verification.
fn popup_closed<T>(snapshot: Result<Option<T>, ReadError>) -> Result<bool, ReadError> {
    match snapshot {
        Ok(None) => Ok(true),
        Ok(Some(_)) | Err(ReadError::IncompleteSnapshot) => Ok(false),
        Err(error) => Err(error),
    }
}

impl SearchRegion {
    pub(super) fn requires_search(&self, target: &ConversationTarget) -> bool {
        // Equal titles do not identify the same chat across contact/group filters.
        matches!(target, ConversationTarget::Name { .. })
            && self.confirmed_target.as_ref() != Some(target)
    }
}

pub(in crate::ui) struct SearchAccess {
    bus: Connection,
    search: ObjectRefOwned,
    editor: Option<ObjectRefOwned>,
    root: ObjectRefOwned,
    frame: ObjectRefOwned,
    pid: u32,
    target: Target,
    updates: watch::Receiver<()>,
    popup: Option<ObjectRefOwned>,
    owned_query: Option<String>,
    english: bool,
}

fn locate_controls(
    snapshot: &UiSnapshot,
) -> Result<(&UiNode, &UiNode, Option<&UiNode>), ReadError> {
    let mut searches = snapshot.nodes.iter().filter(|node| {
        node.role == "text"
            && node.state.editable
            && ["搜索", "Search"].contains(&node.name.as_str())
            && snapshot.is_visible(node)
    });
    let search = searches.next().ok_or(ReadError::IncompleteSnapshot)?;
    if searches.next().is_some() {
        return Err(ReadError::IncompleteSnapshot);
    }
    let frame = snapshot
        .frame_of(search)
        .and_then(|id| snapshot.node(id))
        .ok_or(ReadError::ConversationChanged)?;
    let mut editors = snapshot.nodes.iter().filter(|node| {
        node.id != search.id
            && node.role == "text"
            && node.state.editable
            && snapshot.is_visible(node)
            && snapshot.frame_of(node) == Some(frame.id)
    });
    // 登录后可能停在空白消息区，打开第一个会话时编辑框才会出现。
    let editor = editors.next();
    if editors.next().is_some() {
        return Err(ReadError::NoCurrentConversation);
    }
    Ok((search, frame, editor))
}

impl SearchAccess {
    pub(super) fn new(captured: &Captured, state: &Arc<Invalidation>) -> Result<Self, ReadError> {
        match login::status(&captured.snapshot).state {
            LoginState::LoggedIn => {}
            LoginState::BlockedByPopup => return Err(ReadError::PopupBlocked),
            LoginState::Unknown => return Err(ReadError::LoginUnknown),
            _ => return Err(ReadError::WechatNotLoggedIn),
        }
        let snapshot = &captured.snapshot;
        let (search, frame, editor) = locate_controls(snapshot)?;
        Ok(Self {
            bus: captured.bus.clone(),
            search: captured.objects[search.id].clone(),
            editor: editor.map(|node| captured.objects[node.id].clone()),
            root: captured.objects[frame.parent.ok_or(ReadError::IncompleteSnapshot)?].clone(),
            frame: captured.objects[frame.id].clone(),
            pid: snapshot.pid,
            target: Target {
                frame: frame.bounds.ok_or(ReadError::ConversationChanged)?,
                frame_name: frame.name.clone(),
                bounds: search.bounds.ok_or(ReadError::TargetNotVisible)?,
                name: search.name.clone(),
            },
            updates: state.subscribe_search_updates(),
            popup: None,
            owned_query: None,
            english: search.name == "Search",
        })
    }

    pub(in crate::ui) fn focus_target(&self) -> Target {
        self.target.clone()
    }

    async fn check_search(&self) -> Result<(), ReadError> {
        let name = object::read_name(&self.bus, &self.search, "search")
            .await
            .map_err(|_| ReadError::ConversationChanged)?;
        if name != self.target.name {
            return Err(ReadError::ConversationChanged);
        }
        let proxy = object::accessible_proxy(&self.bus, &self.search)
            .await
            .map_err(|_| ReadError::ConversationChanged)?;
        let state = object::read_state(&proxy, "search")
            .await
            .map_err(|_| ReadError::ConversationChanged)?;
        if state.defunct || !state.showing || !state.visible || !state.enabled || !state.editable {
            return Err(ReadError::ConversationChanged);
        }
        Ok(())
    }

    async fn query_text(&self) -> Result<String, ReadError> {
        let proxy = object::text_proxy(&self.bus, &self.search)
            .await
            .map_err(|_| ReadError::ConversationChanged)?;
        // One call, no redundant CharacterCount before GetText.
        telemetry::node_call_on(
            "search",
            "Text.GetText",
            proxy.inner(),
            proxy.get_text(0, -1),
        )
        .await
        .map_err(|_| ReadError::ConversationChanged)
    }

    async fn set_query(&self, value: &str) -> Result<(), ReadError> {
        let proxy = EditableTextProxy::builder(&self.bus)
            .destination(
                self.search
                    .name()
                    .ok_or(ReadError::ConversationChanged)?
                    .as_str(),
            )
            .map_err(|_| ReadError::ConversationChanged)?
            .path(self.search.path_as_str())
            .map_err(|_| ReadError::ConversationChanged)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(|_| ReadError::ConversationChanged)?;
        match telemetry::node_call_on(
            "search",
            "EditableText.SetTextContents",
            proxy.inner(),
            proxy.set_text_contents(value),
        )
        .await
        {
            Ok(true) => Ok(()),
            _ => Err(ReadError::ConversationChanged),
        }
    }

    async fn focus(&self, reference: &ObjectRefOwned) -> Result<(), ReadError> {
        let proxy = ComponentProxy::builder(&self.bus)
            .destination(
                reference
                    .name()
                    .ok_or(ReadError::ConversationChanged)?
                    .as_str(),
            )
            .map_err(|_| ReadError::ConversationChanged)?
            .path(reference.path_as_str())
            .map_err(|_| ReadError::ConversationChanged)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(|_| ReadError::ConversationChanged)?;
        match telemetry::node_call_on(
            "search_focus",
            "Component.GrabFocus",
            proxy.inner(),
            proxy.grab_focus(),
        )
        .await
        {
            Ok(true) => Ok(()),
            _ => Err(ReadError::ConversationChanged),
        }
    }

    // Opening/closing this popup changes X11 topology by design. A send-plan
    // WindowRevision cannot span the search. x_action validates the live main
    // window, geometry and occlusion again at the actual click instead.
    pub(in crate::ui) async fn start(
        &mut self,
        requested: &ConversationTarget,
    ) -> Result<(), ReadError> {
        if self.english && crate::runtime::linux::trial::active() {
            return Err(ReadError::ConversationChanged);
        }
        self.check_search().await?;
        if !self.query_text().await?.is_empty() {
            return Err(ReadError::SearchNotEmpty);
        }
        if self.bus.is_closed() {
            return Err(ReadError::ConversationChanged);
        }
        self.focus(&self.search).await?;
        let query = match requested {
            ConversationTarget::Name { name, .. } => name.clone(),
            ConversationTarget::FileTransfer {} => if self.english {
                "File Transfer"
            } else {
                "文件传输助手"
            }
            .into(),
        };
        // Set ownership before the call: even an error can mean the text was applied.
        self.owned_query = Some(query.clone());
        self.set_query(&query).await
    }

    async fn find_popup(&mut self) -> Result<Option<ObjectRefOwned>, ReadError> {
        // Qt exposes the popup under an application-root filler, beside the main
        // frame. Prune the entire main frame; never rescan its message/sidebar rows.
        let mut stack = vec![(self.root.clone(), 0)];
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let mut examined = 0;
        while let Some((parent, depth)) = stack.pop() {
            if !seen.insert(parent.clone()) {
                continue;
            }
            if seen.len() > MAX_SEARCH_NODES || depth > 16 {
                return Err(ReadError::IncompleteSnapshot);
            }
            let children = object::read_children(&self.bus, &parent, "search_discovery")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            for child in children {
                if child == self.frame {
                    continue;
                }
                examined += 1;
                if examined > MAX_SEARCH_NODES {
                    return Err(ReadError::IncompleteSnapshot);
                }
                let proxy = object::accessible_proxy(&self.bus, &child)
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?;
                let role = telemetry::node_call_on(
                    "search_discovery",
                    "Accessible.GetRole",
                    proxy.inner(),
                    proxy.get_role(),
                )
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
                if role == Role::List {
                    if self.is_popup(&child).await? {
                        found.push(child);
                    }
                    continue;
                }
                if matches!(
                    role,
                    Role::Text
                        | Role::Entry
                        | Role::ListItem
                        | Role::Label
                        | Role::Button
                        | Role::Icon
                        | Role::Image
                ) {
                    continue;
                }
                let state = object::read_state(&proxy, "search_discovery")
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?;
                if state.showing && state.visible && !state.defunct {
                    stack.push((child, depth + 1));
                }
            }
        }
        search::unique(found)
    }

    async fn is_popup(&self, reference: &ObjectRefOwned) -> Result<bool, ReadError> {
        let proxy = object::accessible_proxy(&self.bus, reference)
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        let role = telemetry::node_call_on(
            "search_popup",
            "Accessible.GetRole",
            proxy.inner(),
            proxy.get_role(),
        )
        .await
        .map_err(|_| ReadError::IncompleteSnapshot)?;
        if role != Role::List {
            return Ok(false);
        }
        if !object::read_name(&self.bus, reference, "search_popup")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            .is_empty()
        {
            return Ok(false);
        }
        let state = object::read_state(&proxy, "search_popup")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        Ok(state.showing && state.visible && !state.defunct)
    }

    async fn sample(
        &mut self,
        requested: &ConversationTarget,
    ) -> Result<Option<(Target, crate::model::Rect)>, ReadError> {
        if self.bus.is_closed() {
            return Err(ReadError::ConversationChanged);
        }
        if self.popup.is_none() {
            self.popup = Box::pin(self.find_popup()).await?;
        }
        let Some(popup) = &self.popup else {
            return Ok(None);
        };
        let query = self
            .owned_query
            .as_deref()
            .ok_or(ReadError::ConversationChanged)?;
        let children = object::read_children(&self.bus, popup, "search_results")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        if children.len() > MAX_SEARCH_NODES {
            return Err(ReadError::IncompleteSnapshot);
        }
        let trial = crate::runtime::linux::trial::active();
        let mut after_features = false;
        let mut after_contacts = false;
        let mut section = None;
        let mut matches = Vec::new();
        for (index, child) in children.iter().enumerate() {
            let name = object::read_name(&self.bus, child, "search_result")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            if trial {
                // Only the first local section is eligible. Later history and web
                // suggestions can repeat the exact same label.
                let expected = if matches!(requested, ConversationTarget::Name { .. }) {
                    "联系人"
                } else {
                    "功能"
                };
                if index == 0 && name != expected {
                    return Err(ReadError::AmbiguousTarget);
                }
                if index <= 1 || search::heading(&name).is_some() {
                    let height = object::read_screen_bounds(&self.bus, child, "search_target")
                        .await
                        .map_err(|_| ReadError::TargetNotVisible)?
                        .height;
                    if trial_boundary(index, &name, height)? {
                        break;
                    }
                }
                if index == 1 && name != query {
                    return Err(ReadError::AmbiguousTarget);
                }
                if let ConversationTarget::Name { .. } = requested {
                    let direct = std::mem::replace(&mut after_contacts, name == "联系人");
                    if name.eq_ignore_ascii_case(query) {
                        if !direct || name != query {
                            return Err(ReadError::AmbiguousTarget);
                        }
                        matches.push(child);
                    }
                } else if trial_row(&mut after_features, &name, query)? {
                    matches.push(child);
                }
                continue;
            }
            if let Some(h) = search::heading(&name) {
                // A contact named exactly like a heading cannot safely be classified
                // from Name alone. Do not guess or add geometry calls to every row.
                if name == query {
                    return Err(ReadError::AmbiguousTarget);
                }
                // The terminal network section contains suggestions, not chats.
                // Do not query any of its item names, states or interfaces.
                if h == search::Section::Network {
                    break;
                }
                section = Some(h);
            } else if name == query && search::accepts(requested, section) {
                matches.push(child);
            }
        }
        let Some(candidate) = search::unique(matches)? else {
            return Ok(None);
        };
        let proxy = object::accessible_proxy(&self.bus, candidate)
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        let role = telemetry::node_call_on(
            "search_target",
            "Accessible.GetRole",
            proxy.inner(),
            proxy.get_role(),
        )
        .await
        .map_err(|_| ReadError::IncompleteSnapshot)?;
        let state = object::read_state(&proxy, "search_target")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        if role != Role::ListItem
            || state.defunct
            || !state.visible
            || !state.showing
            || !state.enabled
        {
            return Ok(None);
        }
        let bounds = object::read_screen_bounds(&self.bus, candidate, "search_target")
            .await
            .map_err(|_| ReadError::TargetNotVisible)?;
        let clip = object::read_screen_bounds(&self.bus, popup, "search_popup")
            .await
            .map_err(|_| ReadError::TargetNotVisible)?;
        if !bounds.has_area() || !clip.contains(bounds) || !self.target.frame.contains(bounds) {
            return Err(ReadError::TargetNotVisible);
        }
        // Query echoes and object paths can survive an in-place row update. Check
        // the selected name and membership after geometry, immediately before click.
        if self.query_text().await? != query {
            return Err(ReadError::ConversationChanged);
        }
        if object::read_name(&self.bus, candidate, "search_target")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            != query
            || object::read_children(&self.bus, popup, "search_results")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?
                != children
        {
            return Ok(None);
        }
        if self.bus.is_closed() {
            return Err(ReadError::ConversationChanged);
        }
        Ok(Some((
            Target {
                bounds,
                name: query.into(),
                ..self.target.clone()
            },
            clip,
        )))
    }

    async fn wake(&mut self, deadline: Instant) {
        // Missing notifications never block a command forever. No busy polling,
        // and no fixed 'search complete' delay when a usable target is available.
        let until = deadline.min(Instant::now() + FALLBACK);
        if tokio::time::timeout_at(until, self.updates.changed())
            .await
            .is_ok_and(|r| r.is_err())
        {
            tokio::time::sleep_until(until).await;
        }
    }

    pub(in crate::ui) async fn candidate(
        &mut self,
        requested: &ConversationTarget,
    ) -> Result<(Target, crate::model::Rect), ReadError> {
        let deadline = Instant::now() + BUDGET;
        loop {
            if Instant::now() >= deadline {
                return Err(ReadError::TargetNotFound);
            }
            self.updates.borrow_and_update();
            match tokio::time::timeout_at(deadline, Box::pin(self.sample(requested))).await {
                Ok(Ok(Some(target))) => return Ok(target),
                Ok(Ok(None)) => {}
                Ok(Err(ReadError::IncompleteSnapshot)) => self.popup = None,
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(ReadError::CaptureTimedOut),
            }
            if Instant::now() >= deadline {
                return Err(ReadError::TargetNotFound);
            }
            self.wake(deadline).await;
        }
    }

    pub(in crate::ui) async fn opened(
        &mut self,
        requested: &ConversationTarget,
    ) -> Result<(), ReadError> {
        let deadline = Instant::now() + BUDGET;
        loop {
            self.updates.borrow_and_update();
            if self.bus.is_closed() {
                return Err(ReadError::ConversationChanged);
            }
            if crate::runtime::linux::trial::active() {
                if Instant::now() >= deadline {
                    return Err(ReadError::ConversationNotOpened);
                }
                let snapshot = tokio::time::timeout_at(deadline, Box::pin(self.find_popup()))
                    .await
                    .map_err(|_| ReadError::ConversationNotOpened)?;
                if !popup_closed(snapshot)? {
                    self.wake(deadline).await;
                    continue;
                }
            }
            if let Some(editor) = &self.editor {
                let name = tokio::time::timeout_at(
                    deadline,
                    object::read_name(&self.bus, editor, "editor"),
                )
                .await;
                match name {
                    Ok(Ok(name)) if crate::wechat::navigation::matches_title(requested, &name) => {
                        return Ok(());
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) => self.editor = None,
                    Err(_) => return Err(ReadError::ConversationNotOpened),
                }
            }
            if self.editor.is_none()
                && let Some(editor) = tokio::time::timeout_at(
                    deadline,
                    Box::pin(self.discover_opened_editor(requested)),
                )
                .await
                .map_err(|_| ReadError::ConversationNotOpened)??
            {
                self.editor = Some(editor);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ReadError::ConversationNotOpened);
            }
            self.wake(deadline).await;
        }
    }

    async fn discover_opened_editor(
        &self,
        requested: &ConversationTarget,
    ) -> Result<Option<ObjectRefOwned>, ReadError> {
        // 只在缺少可用编辑框引用时重新定位，导航采集跳过消息和侧栏行。
        let captured = capture_on(&self.bus, &self.root, self.pid, Scope::Navigation).await?;
        let snapshot = &captured.snapshot;
        match crate::wechat::current_conversation(snapshot) {
            Ok(chat)
                if snapshot
                    .frame_of(chat.editor)
                    .is_some_and(|id| captured.objects[id] == self.frame)
                    && crate::wechat::navigation::matches_title(requested, &chat.editor.name) =>
            {
                Ok(Some(captured.objects[chat.editor.id].clone()))
            }
            Ok(_) | Err(ReadError::NoCurrentConversation | ReadError::IncompleteSnapshot) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(in crate::ui) async fn close(&mut self) -> Result<(), ReadError> {
        let Some(query) = self.owned_query.take() else {
            return Ok(());
        };
        self.check_search().await?;
        let current = self.query_text().await?;
        // Preserve foreign search input, and never touch message-editor contents.
        if !current.is_empty() && current != query {
            return Err(ReadError::ConversationChanged);
        }
        if !current.is_empty() {
            self.set_query("").await?;
        }
        self.popup = None;
        if let Some(editor) = &self.editor {
            self.focus(editor).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wechat::ChatType;

    #[test]
    fn search_can_start_on_the_logged_in_main_window_without_a_chat_editor() {
        let mut snapshot: UiSnapshot = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/visible-friend.json"
        ))
        .unwrap();
        let (_, _, editor) = locate_controls(&snapshot).unwrap();
        let editor_id = editor.unwrap().id;
        snapshot.nodes[editor_id].state.visible = false;
        assert_eq!(login::status(&snapshot).state, LoginState::LoggedIn);
        let (search, frame, editor) = locate_controls(&snapshot).unwrap();
        assert!(editor.is_none());
        assert_eq!(snapshot.frame_of(search), Some(frame.id));
    }

    #[test]
    fn switching_type_cannot_reuse_a_same_name_draft_binding() {
        let named = |chat_type| ConversationTarget::Name {
            name: "同名目标".into(),
            chat_type,
        };
        let contact = named(Some(ChatType::Contact));
        let mut region = SearchRegion::default();
        assert!(region.requires_search(&contact));
        region.confirmed_target = Some(contact.clone());
        assert!(!region.requires_search(&contact));
        assert!(region.requires_search(&named(Some(ChatType::Group))));
        assert!(region.requires_search(&named(None)));
        assert!(!region.requires_search(&ConversationTarget::FileTransfer {}));
    }
}

#[cfg(test)]
mod trial_tests {
    use super::*;
    #[test]
    fn popup_teardown_requires_a_complete_observation() {
        assert_eq!(popup_closed(Ok(Some(()))), Ok(false));
        assert_eq!(
            popup_closed::<()>(Err(ReadError::IncompleteSnapshot)),
            Ok(false)
        );
        assert_eq!(popup_closed::<()>(Ok(None)), Ok(true));
        for error in [ReadError::AmbiguousTarget, ReadError::ConversationChanged] {
            assert_eq!(popup_closed::<()>(Err(error)), Err(error));
        }
    }

    #[test]
    fn history_boundary_must_be_a_real_heading() {
        assert_eq!(trial_boundary(2, "聊天记录", 32), Ok(true));
        assert!(trial_boundary(2, "聊天记录", 64).is_err());
        assert!(trial_boundary(1, "result", 34).is_err());
        assert!(trial_boundary(2, "联系人", 32).is_err());
    }
    #[test]
    fn only_immediate_localized_feature_is_accepted() {
        let q = "文件传输助手";
        let mut direct = false;
        assert!(!trial_row(&mut direct, "功能", q).unwrap());
        assert!(trial_row(&mut direct, q, q).unwrap());
        assert!(trial_row(&mut direct, q, q).is_err());
        for heading in ["最常使用", "Top Hits", "未知", "群聊", "公众号"] {
            trial_row(&mut direct, "功能", q).unwrap();
            trial_row(&mut direct, heading, q).unwrap();
            assert!(trial_row(&mut direct, q, q).is_err());
        }
        assert!(trial_row(&mut direct, "File Transfer", q).is_err());
        assert!(trial_row(&mut direct, "功能", "File Transfer").is_err());
    }
}
