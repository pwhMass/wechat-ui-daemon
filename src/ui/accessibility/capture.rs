// SPDX-License-Identifier: MIT

use super::object::{read_message_row, read_node};
use crate::{
    error::ReadError,
    model::{CaptureIssue, MAX_DEPTH, MAX_NODES, UiSnapshot},
    telemetry::{self, Stage},
    wechat,
};
use atspi::{ObjectRefOwned, zbus::Connection};
use std::{
    collections::HashSet,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Full,
    Navigation,
    Messages,
}

// 连接和对象引用保留在实例内部，绝不把 D-Bus 引用作为 HTTP 控件 ID 暴露。
#[derive(Clone)]
pub(super) struct Captured {
    pub(super) snapshot: UiSnapshot,
    pub(super) bus: Connection,
    pub(super) objects: Vec<ObjectRefOwned>,
    pub(super) children: Vec<Vec<ObjectRefOwned>>,
    /// None covers all loaded rows; Some(n) samples the tail for requests up to n.
    pub(super) message_limit: Option<usize>,
}

pub(super) async fn capture_on(
    bus: &Connection,
    root: &ObjectRefOwned,
    pid: u32,
    scope: Scope,
) -> Result<Captured, ReadError> {
    telemetry::measure("capture_bound", async {
        let started = Instant::now();
        let captured_at_unix_ms = now_ms();
        let mut walk = Stage::new("walk_nodes");
        let mut snapshot = UiSnapshot {
            pid,
            captured_at_unix_ms,
            elapsed_ms: 0,
            truncated: false,
            issues: Vec::new(),
            nodes: Vec::new(),
            observation: None,
        };
        let mut stack = vec![(root.clone(), None, 0_usize)];
        let mut seen = HashSet::new();
        let mut objects = Vec::new();
        let mut links = Vec::new();
        while let Some((object, parent, depth)) = stack.pop() {
            if object.is_null() {
                continue;
            }
            // 对象路径只在所属 D-Bus 连接内唯一，因此必须连同连接名一起判重。
            let key = (
                object.name_as_str().map(str::to_owned),
                object.path_as_str().to_owned(),
            );
            if !seen.insert(key) {
                continue;
            }
            if snapshot.nodes.len() >= MAX_NODES {
                snapshot.truncated = true;
                snapshot.issues.push(CaptureIssue {
                    node: parent,
                    code: "node_limit".into(),
                });
                break;
            }
            if depth > MAX_DEPTH {
                snapshot.truncated = true;
                snapshot.issues.push(CaptureIssue {
                    node: parent,
                    code: "depth_limit".into(),
                });
                continue;
            }
            let parent_node = parent.and_then(|id| snapshot.node(id));
            let control = match parent_node {
                None => "application_root",
                Some(node) if node.role == "application" => "window_candidate",
                Some(node) if wechat::is_messages_list(node) => "message_row",
                Some(node) if wechat::navigation::is_sidebar(node) => "sidebar_row",
                _ => "discovery_node",
            };
            let id = snapshot.nodes.len();
            let node = match parent_node {
                Some(list) if scope == Scope::Messages && wechat::is_messages_list(list) => {
                    read_message_row(bus, &object, id, list.id)
                        .await
                        .map(|row| row.map(|row| (row, Vec::new())))
                }
                _ => read_node(bus, &object, id, parent, scope, control).await,
            };
            match node {
                Ok(Some((node, children))) => {
                    let id = node.id;
                    snapshot.nodes.push(node);
                    objects.push(object);
                    links.push(children.clone());
                    stack.extend(
                        children
                            .into_iter()
                            // 栈是后进先出，逆序压入才能保留控件原来的先后顺序。
                            .rev()
                            .map(|child| (child, Some(id), depth + 1)),
                    );
                }
                Ok(None) => {}
                Err(_) => snapshot.issues.push(CaptureIssue {
                    node: parent,
                    code: "node_read_failed".into(),
                }),
            }
        }
        walk.ok();
        drop(walk);
        telemetry::capture_stats(
            snapshot.nodes.len(),
            snapshot.issues.len(),
            snapshot.truncated,
        );
        snapshot.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(Captured {
            snapshot,
            bus: bus.clone(),
            objects,
            children: links,
            message_limit: None,
        })
    })
    .await
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
