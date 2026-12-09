// SPDX-License-Identifier: MIT
use super::super::{capture::now_ms, object};
use super::*;
use crate::{
    login::intro,
    model::{UiNode, UiState},
};

impl Session {
    /// 只展开较小的额外窗口。主窗口保留为定位桩，不读取会话行、搜索正文或消息。
    pub(in crate::ui) async fn intro_target(
        &mut self,
    ) -> Result<Option<(Target, crate::ui::invalidation::WindowRevision)>, ReadError> {
        self.ensure().await?;
        let c = self.connected.as_ref().unwrap();
        let revision = c.invalidation.window_revision();
        let roots = object::read_children(&c.bus, &c.root, "intro_application")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        let mut snapshot = UiSnapshot {
            pid: self.config.pid.unwrap(),
            captured_at_unix_ms: now_ms(),
            elapsed_ms: 0,
            truncated: false,
            issues: vec![],
            observation: None,
            nodes: vec![UiNode {
                id: 0,
                parent: None,
                role: "application".into(),
                name: String::new(),
                name_truncated: false,
                bounds: None,
                state: UiState {
                    visible: true,
                    showing: true,
                    ..UiState::default()
                },
                interfaces: vec![],
                text: None,
                text_truncated: false,
            }],
        };
        let mut frames = Vec::new();
        for reference in roots {
            if let Some((node, _)) = object::read_node_properties(
                &c.bus,
                &reference,
                snapshot.nodes.len(),
                Some(0),
                false,
                "intro_frame",
            )
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            {
                if node.role != "frame" {
                    return Ok(None);
                }
                frames.push((node.id, reference));
                snapshot.nodes.push(node);
            }
        }
        if frames.len() != 2
            || snapshot
                .nodes
                .iter()
                .skip(1)
                .any(|n| !intro::is_wechat_frame(n))
        {
            return Ok(None);
        }
        let Some((popup, reference)) = frames.into_iter().min_by_key(|(id, _)| {
            snapshot.nodes[*id]
                .bounds
                .map_or(0, |b| i64::from(b.width) * i64::from(b.height))
        }) else {
            return Ok(None);
        };
        let mut stack = vec![(reference, popup, 0)];
        while let Some((reference, parent, depth)) = stack.pop() {
            if depth >= 8 || snapshot.nodes.len() >= 32 {
                return Err(ReadError::IncompleteSnapshot);
            }
            for child in object::read_children(&c.bus, &reference, "intro_container")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?
            {
                if snapshot.nodes.len() >= 32 {
                    return Err(ReadError::IncompleteSnapshot);
                }
                let Some((node, _)) = object::read_node_properties(
                    &c.bus,
                    &child,
                    snapshot.nodes.len(),
                    Some(parent),
                    false,
                    "intro_control",
                )
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?
                else {
                    continue;
                };
                // 独立聊天和设置窗口可能也较小；遇到输入框或列表立即退出，绝不展开消息行。
                if node.state.editable || ["list", "text"].contains(&node.role.as_str()) {
                    return Ok(None);
                }
                if !["label", "button"].contains(&node.role.as_str()) {
                    stack.push((child, node.id, depth + 1));
                }
                snapshot.nodes.push(node);
            }
        }
        if c.bus.is_closed() || !revision.topology_is_current() {
            return Err(ReadError::IncompleteSnapshot);
        }
        telemetry::region_stats(snapshot.nodes.len());
        Ok(intro::plan(&snapshot).map(|target| (target, revision)))
    }
}
