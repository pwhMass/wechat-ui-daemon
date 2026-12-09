// SPDX-License-Identifier: MIT
use super::super::{
    capture::{Captured, now_ms},
    connection::owner_pid,
    object,
};
use super::checkpoints::CheckedWindow;
use crate::{
    draft::Editor,
    error::ReadError,
    model::{UiNode, UiSnapshot},
    send::regions::Regions,
    telemetry,
    ui::{
        Target, UiConfig,
        invalidation::{DeleteTraceGuard, EditorTextChange, Invalidation, WindowRevision},
    },
    wechat::{self, ConversationTarget},
};
use atspi::{
    ObjectRefOwned,
    zbus::{Connection, fdo::DBusProxy},
};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// 发送命令持有的组件定位。聚焦/点击会使 Session 的数据缓存失效，但不会丢弃本命令
/// 的只读句柄。这里只核对点击前需要的窗口、输入框及发送按钮。
pub(in crate::ui) struct SendAccess {
    seed: Captured,
    regions: Regions,
    config: UiConfig,
    invalidation: Arc<Invalidation>,
    login: crate::ui::auth::Lease,
}
impl SendAccess {
    pub(in crate::ui) async fn prepare_media(
        &self,
        target: &ConversationTarget,
    ) -> Result<Option<(Editor, WindowRevision)>, ReadError> {
        self.login.check()?;
        let snapshot = &self.seed.snapshot;
        let chat = wechat::current_conversation(snapshot)?;
        if !wechat::navigation::matches_title(target, &chat.editor.name) {
            return Ok(None);
        }
        let revision = self.invalidation.window_revision();
        super::checkpoints::check_window(&self.seed).await?;
        let editor_ref = &self.seed.objects[self.regions.editor];
        let name = object::read_name(&self.seed.bus, editor_ref, "editor")
            .await
            .map_err(|_| ReadError::DraftEditorUnavailable)?;
        if name != chat.editor.name {
            return Err(ReadError::ConversationChanged);
        }
        let proxy = object::text_proxy(&self.seed.bus, editor_ref)
            .await
            .map_err(|_| ReadError::DraftEditorUnavailable)?;
        if telemetry::node_call_on(
            "editor",
            "Text.CharacterCount",
            proxy.inner(),
            proxy.character_count(),
        )
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?
            != 0
        {
            return Err(ReadError::DraftNotEmpty);
        }
        if !self.index_usable() || !revision.is_current() {
            revision.trace_rejected("media_prepare", Some(self.seed.bus.is_closed()));
            return Err(ReadError::IncompleteSnapshot);
        }
        let frame = &snapshot.nodes[self.regions.frame];
        Ok(Some((
            Editor {
                pid: snapshot.pid,
                node_id: self.regions.editor,
                control: Target {
                    frame: frame.bounds.ok_or(ReadError::SendControlUnavailable)?,
                    frame_name: frame.name.clone(),
                    bounds: chat
                        .editor
                        .bounds
                        .ok_or(ReadError::DraftEditorUnavailable)?,
                    name,
                },
            },
            revision,
        )))
    }

    pub(in crate::ui) fn media_updates(&self) -> Option<watch::Receiver<Option<EditorTextChange>>> {
        self.invalidation.subscribe_media_updates()
    }

    pub(in crate::ui) async fn media_button(
        &self,
        editor: &Editor,
        revision: &WindowRevision,
    ) -> Result<Target, ReadError> {
        if !self.index_usable() || !revision.is_current() {
            revision.trace_rejected("media_controls_before", Some(self.seed.bus.is_closed()));
            return Err(ReadError::ConversationChanged);
        }
        let reference = &self.seed.objects[self.regions.editor];
        let text = object::text_proxy(&self.seed.bus, reference)
            .await
            .map_err(|_| ReadError::AttachmentPrepareUnknown)?;
        // 只读一次全文就能排除额外文字或多个附件，不先查询 CharacterCount。
        let body =
            telemetry::node_call_on("editor", "Text.GetText", text.inner(), text.get_text(0, -1))
                .await
                .map_err(|_| ReadError::AttachmentPrepareUnknown)?;
        if body != "\u{fffc}" {
            return Err(ReadError::AttachmentPrepareUnknown);
        }
        if object::read_name(&self.seed.bus, reference, "editor")
            .await
            .map_err(|_| ReadError::AttachmentPrepareUnknown)?
            != editor.control.name
        {
            return Err(ReadError::ConversationChanged);
        }
        let [button] = self.regions.buttons.as_slice() else {
            return Err(ReadError::SendControlUnavailable);
        };
        let proxy = object::accessible_proxy(&self.seed.bus, &self.seed.objects[*button])
            .await
            .map_err(|_| ReadError::SendControlUnavailable)?;
        let state = object::read_state(&proxy, "send_button")
            .await
            .map_err(|_| ReadError::SendControlUnavailable)?;
        let bounds =
            object::read_screen_bounds(&self.seed.bus, &self.seed.objects[*button], "send_button")
                .await
                .map_err(|_| ReadError::SendControlUnavailable)?;
        if !self.index_usable() || !revision.is_current() {
            revision.trace_rejected("media_controls_after", Some(self.seed.bus.is_closed()));
            return Err(ReadError::SendControlUnavailable);
        }
        if !state.enabled
            || !state.visible
            || !state.showing
            || state.defunct
            || !editor.control.frame.contains(bounds)
            || !bounds.has_area()
        {
            return Err(ReadError::SendControlUnavailable);
        }
        Ok(Target {
            bounds,
            name: self.seed.snapshot.nodes[*button].name.clone(),
            ..editor.control.clone()
        })
    }
    pub(super) fn new(
        seed: Captured,
        config: UiConfig,
        invalidation: Arc<Invalidation>,
    ) -> Result<Self, ReadError> {
        let regions = Regions::new(&seed.snapshot)?;
        Ok(Self {
            seed,
            regions,
            config,
            login: invalidation.login.lease(),
            invalidation,
        })
    }
    pub(in crate::ui) fn send_editor(&self, editor: &Editor) -> Result<SendEditor, ReadError> {
        self.login.check()?;
        if editor.node_id != self.regions.editor {
            return Err(ReadError::SendControlUnavailable);
        }
        SendEditor::new(&self.seed, &self.config, editor, self.login.clone())
    }

    fn index_usable(&self) -> bool {
        self.login.check().is_ok() && self.invalidation.healthy() && !self.seed.bus.is_closed()
    }

    pub(in crate::ui) async fn snapshot(
        &self,
        expected_count: usize,
        checked_window: Option<&CheckedWindow>,
    ) -> Result<(UiSnapshot, bool), ReadError> {
        telemetry::measure("send_control_snapshot", async {
            if !self.index_usable() {
                return Err(ReadError::IncompleteSnapshot);
            }
            let pid = self.config.find_process()?;
            let root = &self.seed.objects[self.regions.root];
            let bus = &self.seed.bus;
            let frame = self.regions.frame;
            let checked_window = checked_window.filter(|window| {
                pid == self.seed.snapshot.pid
                    && window.matches(
                        &self.invalidation,
                        root,
                        &self.seed.objects[frame],
                        self.seed.snapshot.nodes[frame].bounds,
                    )
            });
            let editor = self.regions.editor;
            let editor_ref = &self.seed.objects[editor];
            let mut snapshot = self.seed.snapshot.clone();
            telemetry::Context::current().capture_path(
                "send_control_region",
                if checked_window.is_some() {
                    "reuse_draft_window"
                } else {
                    "recheck_window"
                },
            );
            if let Some(window) = checked_window {
                snapshot.nodes[frame].state = window.state.clone();
            } else {
                let proxy = DBusProxy::new(bus)
                    .await
                    .map_err(|_| ReadError::AccessibilityUnavailable)?;
                if owner_pid(&proxy, root).await != Some(pid) {
                    return Err(ReadError::AccessibilityUnavailable);
                }
                if object::read_children(bus, root, "application_root")
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?
                    != self.seed.children[self.regions.root]
                {
                    return Err(ReadError::IncompleteSnapshot);
                }
                snapshot.nodes[frame] = self.refresh_control(frame, "window").await?;
            }
            let mut editor_node = self.refresh_control(editor, "editor").await?;
            let text = object::text_proxy(bus, editor_ref)
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            let count = telemetry::node_call_on(
                "editor",
                "Text.CharacterCount",
                text.inner(),
                text.character_count(),
            )
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
            // 用微信实际报告的 UTF-16 长度读全文，避免只读预期长度时漏掉多余的后缀。
            if usize::try_from(count).ok() != Some(expected_count) {
                return Err(ReadError::DraftOutcomeUnknown);
            }
            editor_node.text = Some(
                telemetry::node_call_on(
                    "editor",
                    "Text.GetText",
                    text.inner(),
                    text.get_text(0, count),
                )
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?,
            );
            editor_node.text_truncated = false;
            let [button] = self.regions.buttons.as_slice() else {
                return Err(ReadError::SendControlUnavailable);
            };
            let button_ref = &self.seed.objects[*button];
            let button_node = self.refresh_control(*button, "send_button").await?;
            if object::read_name(bus, button_ref, "send_button")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?
                != button_node.name
            {
                return Err(ReadError::IncompleteSnapshot);
            }
            let mut reads = if checked_window.is_some() { 2 } else { 4 };
            if let Some(parent) = button_node.parent.filter(|parent| *parent != frame) {
                snapshot.nodes[parent] = self
                    .refresh_control(parent, "send_button_parent")
                    .await
                    .map_err(|_| ReadError::SendControlUnavailable)?;
                if !object::read_children(bus, &self.seed.objects[parent], "send_button_parent")
                    .await
                    .map_err(|_| ReadError::SendControlUnavailable)?
                    .contains(button_ref)
                {
                    return Err(ReadError::SendControlUnavailable);
                }
                reads += 1;
            }
            snapshot.nodes[*button] = button_node;
            // 同一个编辑框引用可能切换到其他会话，正文及按钮核对之后再确认一次名称。
            let editor_name = object::read_name(bus, editor_ref, "editor")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            if editor_name != editor_node.name {
                return Err(ReadError::ConversationChanged);
            }
            snapshot.nodes[editor] = editor_node;
            if self.config.find_process()? != pid {
                return Err(ReadError::ProcessNotFound);
            }
            if !self.index_usable() || checked_window.is_some_and(|window| !window.is_current()) {
                return Err(ReadError::IncompleteSnapshot);
            }
            snapshot.captured_at_unix_ms = now_ms();
            snapshot.observation = None;
            telemetry::region_stats(reads);
            Ok((snapshot, checked_window.is_some()))
        })
        .await
    }

    async fn refresh_control(&self, id: usize, control: &'static str) -> Result<UiNode, ReadError> {
        object::refresh_visible_node(
            &self.seed.bus,
            &self.seed.objects[id],
            &self.seed.snapshot.nodes[id],
            control,
        )
        .await
        .map_err(|_| ReadError::IncompleteSnapshot)?
        .ok_or(ReadError::IncompleteSnapshot)
    }
}

/// 一次点击绑定点击前实际核对的输入框。清空确认不可换成后来发现的其他对象。
pub(in crate::ui) struct SendEditor {
    bus: Connection,
    object: ObjectRefOwned,
    config: UiConfig,
    pid: u32,
    chat: String,
    login: crate::ui::auth::Lease,
}

impl SendEditor {
    pub(in crate::ui) async fn wait_for_media(
        &self,
        updates: &mut watch::Receiver<Option<EditorTextChange>>,
        pasted_at: Instant,
    ) -> bool {
        let Some(sender) = self.object.name_as_str() else {
            return false;
        };
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if self.login.check().is_err() {
                    return false;
                }
                {
                    let update = updates.borrow_and_update();
                    if update.as_ref().is_some_and(|change| {
                        change.inserts_media(sender, self.object.path_as_str(), pasted_at)
                    }) {
                        return true;
                    }
                }
                if updates.changed().await.is_err() {
                    return false;
                }
                if updates.borrow().is_none() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false)
    }
    pub(super) fn new(
        captured: &Captured,
        config: &UiConfig,
        editor: &Editor,
        login: crate::ui::auth::Lease,
    ) -> Result<Self, ReadError> {
        if captured.snapshot.pid != editor.pid
            || captured
                .snapshot
                .node(editor.node_id)
                .is_none_or(|node| node.name != editor.control.name)
        {
            return Err(ReadError::SendControlUnavailable);
        }
        let object = captured
            .objects
            .get(editor.node_id)
            .ok_or(ReadError::SendControlUnavailable)?;
        Ok(Self {
            bus: captured.bus.clone(),
            object: object.clone(),
            config: config.clone(),
            pid: editor.pid,
            chat: editor.control.name.clone(),
            login,
        })
    }

    pub(super) fn trace_deletions(
        &self,
        invalidation: &Arc<Invalidation>,
        pressed_at: Arc<OnceLock<Instant>>,
        text_utf16: usize,
    ) -> Option<DeleteTraceGuard> {
        invalidation.trace_deletions(
            self.object.name_as_str()?,
            self.object.path_as_str(),
            pressed_at,
            text_utf16,
        )
    }

    pub(in crate::ui) async fn wait_for_deletion(
        &self,
        updates: &mut watch::Receiver<Option<EditorTextChange>>,
        pressed_at: Instant,
        text_utf16: usize,
    ) -> Option<u64> {
        let sender = self.object.name_as_str()?;
        let started = Instant::now();
        let at = tokio::time::timeout(Duration::from_millis(30), async {
            while updates.changed().await.is_ok() {
                let update = updates.borrow_and_update();
                let deletion = update.as_ref()?;
                if self.login.check().is_ok()
                    && deletion.clears(sender, self.object.path_as_str(), pressed_at, text_utf16)
                    && !self.bus.is_closed()
                    && self.config.find_process().ok() == Some(self.pid)
                {
                    return Some(now_ms());
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        telemetry::Context::current().stage(
            "send_delete_event",
            if at.is_some() { "matched" } else { "readback" },
            started,
        );
        at
    }

    pub(in crate::ui) async fn cleared_at(&self) -> Result<Option<u64>, ReadError> {
        telemetry::measure("check_send_editor_empty", async {
            self.login
                .check()
                .map_err(|_| ReadError::SendOutcomeUnknown)?;
            if self.config.find_process()? != self.pid {
                return Err(ReadError::ProcessNotFound);
            }
            let text = object::text_proxy(&self.bus, &self.object)
                .await
                .map_err(|_| ReadError::AccessibilityUnavailable)?;
            let count = telemetry::measure("send_editor_character_count", async {
                telemetry::node_call_on(
                    "editor",
                    "Text.CharacterCount",
                    text.inner(),
                    text.character_count(),
                )
                .await
                .map_err(|_| ReadError::AccessibilityUnavailable)
            })
            .await?;
            self.login
                .check()
                .map_err(|_| ReadError::SendOutcomeUnknown)?;
            telemetry::region_stats(1);
            match count {
                n if n > 0 => return Ok(None),
                0 => {}
                _ => return Err(ReadError::SendOutcomeUnknown),
            }
            // 微信切换会话时可能复用编辑框引用，只有原会话的空框才算受理。
            let proxy = object::accessible_proxy(&self.bus, &self.object)
                .await
                .map_err(|_| ReadError::AccessibilityUnavailable)?;
            let name = telemetry::measure("send_editor_name", async {
                telemetry::node_call_on("editor", "Accessible.Name", proxy.inner(), proxy.name())
                    .await
                    .map_err(|_| ReadError::AccessibilityUnavailable)
            })
            .await?;
            if name != self.chat {
                return Err(ReadError::ConversationChanged);
            }
            self.login
                .check()
                .map_err(|_| ReadError::SendOutcomeUnknown)?;
            Ok(Some(now_ms()))
        })
        .await
    }
}
