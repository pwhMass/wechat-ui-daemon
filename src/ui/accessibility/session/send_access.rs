// SPDX-License-Identifier: MIT
use crate::{
    draft::Editor,
    error::ReadError,
    model::{UiNode, UiSnapshot},
    send::regions::Regions,
    telemetry,
    ui::{UiConfig, invalidation::Invalidation},
};
use atspi::{
    ObjectRefOwned,
    zbus::{Connection, fdo::DBusProxy},
};
use std::{sync::Arc, time::Instant};

/// 发送命令持有的组件定位。聚焦/点击会使 Session 的数据缓存失效，但不会丢弃本命令
/// 的只读句柄。这里只核对点击前需要的窗口、输入框及发送按钮。
pub(in crate::ui) struct SendAccess {
    seed: super::super::Captured,
    regions: Regions,
    config: UiConfig,
    built: Instant,
    invalidation: Arc<Invalidation>,
}
impl SendAccess {
    pub(super) fn new(
        seed: super::super::Captured,
        config: UiConfig,
        built: Instant,
        invalidation: Arc<Invalidation>,
    ) -> Result<Self, ReadError> {
        let regions = Regions::new(&seed.snapshot)?;
        Ok(Self {
            seed,
            regions,
            config,
            built,
            invalidation,
        })
    }
    pub(in crate::ui) fn send_editor(&self, editor: &Editor) -> Result<SendEditor, ReadError> {
        if editor.node_id != self.regions.editor {
            return Err(ReadError::SendControlUnavailable);
        }
        SendEditor::new(&self.seed, &self.config, editor)
    }

    fn index_usable(&self) -> bool {
        self.built.elapsed() < super::MAX_STRUCTURE_AGE
            && self.invalidation.healthy()
            && !self.seed.bus.is_closed()
    }

    pub(in crate::ui) async fn snapshot(
        &self,
        expected_count: usize,
    ) -> Result<UiSnapshot, ReadError> {
        telemetry::measure("send_control_snapshot", async {
            if !self.index_usable() {
                return Err(ReadError::IncompleteSnapshot);
            }
            let pid = super::super::find_process(&self.config)?;
            let root = &self.seed.objects[self.regions.root];
            let proxy = DBusProxy::new(&self.seed.bus)
                .await
                .map_err(|_| ReadError::AccessibilityUnavailable)?;
            if proxy
                .get_connection_unix_process_id(
                    root.name()
                        .ok_or(ReadError::AccessibilityUnavailable)?
                        .clone()
                        .into(),
                )
                .await
                .ok()
                != Some(pid)
            {
                return Err(ReadError::AccessibilityUnavailable);
            }
            if super::super::read_children(&self.seed.bus, root)
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?
                != self.seed.children[self.regions.root]
            {
                return Err(ReadError::IncompleteSnapshot);
            }
            let bus = &self.seed.bus;
            let frame = self.regions.frame;
            let editor = self.regions.editor;
            let mut snapshot = self.seed.snapshot.clone();
            snapshot.nodes[frame] = self.read_control(frame).await?;
            let mut editor_node = self.read_control(editor).await?;
            if editor_node.name != self.seed.snapshot.nodes[editor].name {
                return Err(ReadError::ConversationChanged);
            }
            let text = super::super::text_proxy(bus, &self.seed.objects[editor])
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            let count = telemetry::node_call(text.character_count())
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            // 用微信实际报告的 UTF-16 长度读全文，避免只读预期长度时漏掉多余的后缀。
            if usize::try_from(count).ok() != Some(expected_count) {
                return Err(ReadError::DraftOutcomeUnknown);
            }
            editor_node.text = Some(
                telemetry::node_call(text.get_text(0, count))
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?,
            );
            snapshot.nodes[editor] = editor_node;
            let [button] = self.regions.buttons.as_slice() else {
                return Err(ReadError::SendControlUnavailable);
            };
            let button_node = self.read_control(*button).await?;
            let mut reads = 4;
            if let Some(parent) = button_node.parent.filter(|parent| *parent != frame) {
                let object = &self.seed.objects[parent];
                snapshot.nodes[parent] =
                    super::super::read_container(bus, object, &self.seed.snapshot.nodes[parent])
                        .await
                        .map_err(|_| ReadError::SendControlUnavailable)?
                        .ok_or(ReadError::SendControlUnavailable)?;
                if !super::super::read_children(bus, object)
                    .await
                    .map_err(|_| ReadError::SendControlUnavailable)?
                    .contains(&self.seed.objects[*button])
                {
                    return Err(ReadError::SendControlUnavailable);
                }
                reads += 1;
            }
            snapshot.nodes[*button] = button_node;
            let editor_name =
                super::super::read_name(&self.seed.bus, &self.seed.objects[self.regions.editor])
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?;
            if editor_name != snapshot.nodes[editor].name {
                return Err(ReadError::ConversationChanged);
            }
            if super::super::find_process(&self.config)? != pid {
                return Err(ReadError::ProcessNotFound);
            }
            if !self.index_usable() {
                return Err(ReadError::IncompleteSnapshot);
            }
            snapshot.captured_at_unix_ms = super::super::now_ms();
            snapshot.observation = None;
            telemetry::region_stats(reads);
            Ok(snapshot)
        })
        .await
    }

    async fn read_control(&self, id: usize) -> Result<UiNode, ReadError> {
        let old = &self.seed.snapshot.nodes[id];
        let (node, _) = super::super::read_node_properties(
            &self.seed.bus,
            &self.seed.objects[id],
            id,
            old.parent,
            false,
        )
        .await
        .map_err(|_| ReadError::IncompleteSnapshot)?
        .ok_or(ReadError::IncompleteSnapshot)?;
        if node.role != old.role || (id != self.regions.editor && node.name != old.name) {
            return Err(ReadError::IncompleteSnapshot);
        }
        Ok(node)
    }
}

/// 一次点击绑定点击前实际核对的输入框。清空确认不可换成后来发现的其他对象。
pub(in crate::ui) struct SendEditor {
    bus: Connection,
    object: ObjectRefOwned,
    config: UiConfig,
    pid: u32,
    chat: String,
}

impl SendEditor {
    pub(super) fn new(
        captured: &super::super::Captured,
        config: &UiConfig,
        editor: &Editor,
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
        })
    }

    pub(in crate::ui) async fn cleared_at(&self) -> Result<Option<u64>, ReadError> {
        telemetry::measure("check_send_editor_empty", async {
            if super::super::find_process(&self.config)? != self.pid {
                return Err(ReadError::ProcessNotFound);
            }
            let text = super::super::text_proxy(&self.bus, &self.object)
                .await
                .map_err(|_| ReadError::AccessibilityUnavailable)?;
            let count = telemetry::measure("send_editor_character_count", async {
                telemetry::node_call(text.character_count())
                    .await
                    .map_err(|_| ReadError::AccessibilityUnavailable)
            })
            .await?;
            telemetry::region_stats(1);
            match count {
                n if n > 0 => return Ok(None),
                0 => {}
                _ => return Err(ReadError::SendOutcomeUnknown),
            }
            // 微信切换会话时可能复用编辑框引用，只有原会话的空框才算受理。
            let proxy = super::super::accessible_proxy(&self.bus, &self.object)
                .await
                .map_err(|_| ReadError::AccessibilityUnavailable)?;
            let name = telemetry::measure("send_editor_name", async {
                telemetry::node_call(proxy.name())
                    .await
                    .map_err(|_| ReadError::AccessibilityUnavailable)
            })
            .await?;
            if name != self.chat {
                return Err(ReadError::ConversationChanged);
            }
            Ok(Some(super::super::now_ms()))
        })
        .await
    }
}
