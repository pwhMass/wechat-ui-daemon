// SPDX-License-Identifier: MIT
use crate::{
    error::ReadError,
    model::UiSnapshot,
    send::regions::{self, Regions},
    telemetry,
    ui::{UiConfig, invalidation::Invalidation},
};
use atspi::zbus::fdo::DBusProxy;
use std::{collections::HashMap, sync::Arc, time::Instant};

/// 发送命令持有的组件定位。聚焦/点击会使 Session 的数据缓存失效，但不会丢弃本命令
/// 的只读句柄。每轮都重新读取列表子项；引用不代表聊天或消息身份。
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
    pub(in crate::ui) async fn snapshot(&self, planning: bool) -> Result<UiSnapshot, ReadError> {
        telemetry::measure("send_region_snapshot", async {
            let started = Instant::now();
            if self.built.elapsed() >= super::MAX_STRUCTURE_AGE
                || !self.invalidation.healthy()
                || self.seed.bus.is_closed()
            {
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
            if planning && self.regions.buttons.is_empty() {
                return Err(ReadError::SendControlUnavailable);
            }
            let mut fresh = HashMap::new();
            let mut links = HashMap::new();
            let mut reads = 0;
            for id in self.regions.anchors(planning) {
                let old = &self.seed.snapshot.nodes[id];
                let object = &self.seed.objects[id];
                if id == self.regions.root {
                    if super::super::read_children(&self.seed.bus, object)
                        .await
                        .map_err(|_| ReadError::IncompleteSnapshot)?
                        != self.seed.children[id]
                    {
                        return Err(ReadError::IncompleteSnapshot);
                    }
                    reads += 1;
                    continue;
                }
                let semantic = [
                    self.regions.editor,
                    self.regions.chats,
                    self.regions.messages,
                ]
                .contains(&id)
                    || ["frame", "button", "label"].contains(&old.role.as_str());
                let observed = if semantic {
                    super::super::read_node(&self.seed.bus, object, id, old.parent).await
                } else {
                    super::super::read_structure(&self.seed.bus, object, old).await
                };
                let (node, children) = observed
                    .map_err(|_| ReadError::IncompleteSnapshot)?
                    .ok_or(ReadError::IncompleteSnapshot)?;
                if node.role != old.role {
                    return Err(ReadError::IncompleteSnapshot);
                }
                if id == self.regions.editor && node.name != old.name {
                    return Err(ReadError::ConversationChanged);
                }
                // 列表子项和编辑框内部可以随数据变化；其他定位父链改变时重新发现。
                if ![
                    self.regions.editor,
                    self.regions.messages,
                    self.regions.chats,
                ]
                .contains(&id)
                    && !["button", "label"].contains(&old.role.as_str())
                    && children != self.seed.children[id]
                {
                    return Err(ReadError::IncompleteSnapshot);
                }
                links.insert(id, children);
                fresh.insert(id, node);
                reads += 1;
            }
            let mut lists = Vec::new();
            for id in [self.regions.chats, self.regions.messages] {
                let refs = links.get(&id).ok_or(ReadError::IncompleteSnapshot)?;
                let mut rows = Vec::new();
                for object in refs {
                    let observed = super::super::read_node(
                        &self.seed.bus,
                        object,
                        self.seed.snapshot.nodes.len() + rows.len(),
                        Some(id),
                    )
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?;
                    reads += 1;
                    if let Some((node, _)) = observed {
                        rows.push(node);
                    }
                }
                lists.push((id, rows));
            }
            // 查完行再核对子项顺序与聊天名称，避免拼接不同会话/不同列表版本。
            for id in [self.regions.chats, self.regions.messages] {
                if super::super::read_children(&self.seed.bus, &self.seed.objects[id])
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?
                    != links[&id]
                {
                    return Err(ReadError::IncompleteSnapshot);
                }
            }
            let editor_name =
                super::super::read_name(&self.seed.bus, &self.seed.objects[self.regions.editor])
                    .await
                    .map_err(|_| ReadError::IncompleteSnapshot)?;
            if editor_name != fresh[&self.regions.editor].name {
                return Err(ReadError::ConversationChanged);
            }
            if super::super::find_process(&self.config)? != pid {
                return Err(ReadError::ProcessNotFound);
            }
            if self.built.elapsed() >= super::MAX_STRUCTURE_AGE || !self.invalidation.healthy() {
                return Err(ReadError::IncompleteSnapshot);
            }
            let lists = lists
                .try_into()
                .map_err(|_| ReadError::IncompleteSnapshot)?;
            let snapshot = regions::assemble(
                &self.seed.snapshot,
                fresh,
                lists,
                super::super::now_ms(),
                started.elapsed().as_millis() as u64,
            )?;
            telemetry::region_stats(reads);
            Ok(snapshot)
        })
        .await
    }
}
