// SPDX-License-Identifier: MIT

use super::super::{
    capture::{Captured, Scope, now_ms},
    object,
};
use crate::{
    error::ReadError,
    model::{MAX_NODES, UiSnapshot},
    telemetry, wechat,
};
use std::{collections::HashSet, time::Instant};

pub(super) struct Anchors {
    root: usize,
    frame: usize,
    messages: usize,
    editor: usize,
    title: usize,
}

impl Anchors {
    pub(super) fn locate(snapshot: &UiSnapshot) -> Result<Self, ReadError> {
        let chat = wechat::current_conversation(snapshot)?;
        let frame = snapshot
            .frame_of(chat.list)
            .ok_or(ReadError::ConversationChanged)?;
        let mut roots = snapshot
            .nodes
            .iter()
            .filter(|node| node.role == "application" && node.parent.is_none());
        let root = roots.next().ok_or(ReadError::IncompleteSnapshot)?;
        if roots.next().is_some() {
            return Err(ReadError::IncompleteSnapshot);
        }
        let labels: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|node| {
                node.role == "label"
                    && node.name == chat.editor.name
                    && !node.name_truncated
                    && snapshot.is_visible(node)
                    && snapshot.frame_of(node) == Some(frame)
            })
            .collect();
        // Qt 会在同一矩形上的父、子标签重复暴露标题，取其中真正显示文字的子标签。
        let mut titles = labels.iter().filter(|node| {
            !labels
                .iter()
                .any(|child| child.parent == Some(node.id) && child.bounds == node.bounds)
        });
        let title = titles.next().ok_or(ReadError::NoCurrentConversation)?;
        if titles.next().is_some() {
            return Err(ReadError::AmbiguousConversation);
        }
        Ok(Self {
            root: root.id,
            frame,
            messages: chat.list.id,
            editor: chat.editor.id,
            title: title.id,
        })
    }
}

pub(super) async fn refresh(
    seed: &Captured,
    scope: Scope,
    limit: usize,
) -> Result<Captured, ReadError> {
    telemetry::measure("refresh_conversation", async {
        let started = Instant::now();
        let chat = wechat::current_conversation(&seed.snapshot)?;
        let mut lists = vec![chat.list.id];
        if scope == Scope::Navigation {
            lists.push(wechat::navigation::sidebar(&seed.snapshot)?.id);
        }
        let mut captured = seed.clone();
        remove_descendants(
            &mut captured.snapshot,
            &mut captured.objects,
            &mut captured.children,
            &lists,
        );
        let mut anchors = Anchors::locate(&captured.snapshot)?;
        let root = &captured.objects[anchors.root];
        if object::read_children(&captured.bus, root, "application_root")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            != captured.children[anchors.root]
        {
            return Err(ReadError::IncompleteSnapshot);
        }

        let mut controls = vec![(anchors.frame, "window")];
        let sidebar = if scope == Scope::Navigation {
            let sidebar = wechat::navigation::sidebar(&captured.snapshot)?;
            if captured.snapshot.frame_of(sidebar) != Some(anchors.frame) {
                return Err(ReadError::ConversationChanged);
            }
            controls.push((sidebar.id, "sidebar"));
            Some(sidebar.id)
        } else {
            None
        };
        controls.extend([(anchors.messages, "messages"), (anchors.editor, "editor")]);
        let mut checked_parents = HashSet::from([anchors.root]);
        let mut layout_changed = false;
        for &(id, control) in &controls {
            let old = &captured.snapshot.nodes[id];
            // 同一父容器只拉一次子项，确认借来的对象仍挂在当前分支。
            if let Some(parent) = old.parent
                && checked_parents.insert(parent)
            {
                let children = object::read_children(
                    &captured.bus,
                    &captured.objects[parent],
                    "anchor_parent",
                )
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
                for &(anchor, _) in controls
                    .iter()
                    .filter(|&&(anchor, _)| captured.snapshot.nodes[anchor].parent == Some(parent))
                {
                    if !children.contains(&captured.objects[anchor]) {
                        return Err(ReadError::IncompleteSnapshot);
                    }
                }
            }
            let (fresh, _) = object::read_node_properties(
                &captured.bus,
                &captured.objects[id],
                id,
                old.parent,
                false,
                control,
            )
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            .filter(|(fresh, _)| fresh.role == old.role)
            .ok_or(ReadError::IncompleteSnapshot)?;
            layout_changed |=
                (id == anchors.frame || sidebar == Some(id)) && fresh.bounds != old.bounds;
            captured.snapshot.nodes[id] = fresh;
        }

        super::title::refresh(&mut captured, anchors.title, anchors.editor).await?;
        // Repair compacts one branch, which can change snapshot-local IDs.
        anchors = Anchors::locate(&captured.snapshot)?;
        let sidebar = if scope == Scope::Navigation {
            Some(wechat::navigation::sidebar(&captured.snapshot)?.id)
        } else {
            None
        };
        controls = vec![
            (anchors.frame, "window"),
            (anchors.messages, "messages"),
            (anchors.editor, "editor"),
        ];
        if scope == Scope::Navigation {
            controls.push((
                wechat::navigation::sidebar(&captured.snapshot)?.id,
                "sidebar",
            ));
        }
        if layout_changed {
            refresh_ancestor_geometry(&mut captured, &controls, anchors.frame).await?;
        }
        // 导航只需要会话行，消息读取只需要消息列表的直接子项。
        let rows = if let Some(sidebar) = sidebar {
            read_rows(&mut captured, sidebar, None).await?
        } else {
            read_rows(&mut captured, anchors.messages, Some(limit)).await?
        };
        // 一组行采集期间，编辑框引用可能跨会话复用。用最后一次实时名称保护归属。
        if object::read_name(&captured.bus, &captured.objects[anchors.editor], "editor")
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            != captured.snapshot.nodes[anchors.editor].name
        {
            return Err(ReadError::ConversationChanged);
        }
        captured.snapshot.captured_at_unix_ms = now_ms();
        captured.snapshot.elapsed_ms = started.elapsed().as_millis() as u64;
        captured.snapshot.observation = None;
        telemetry::region_stats(controls.len() + 1 + rows);
        Ok(captured)
    })
    .await
}

pub(super) fn remove_descendants(
    snapshot: &mut UiSnapshot,
    objects: &mut Vec<atspi::ObjectRefOwned>,
    children: &mut Vec<Vec<atspi::ObjectRefOwned>>,
    lists: &[usize],
) {
    let mut mapping = vec![None; snapshot.nodes.len()];
    for ((mut node, object), old_children) in std::mem::take(&mut snapshot.nodes)
        .into_iter()
        .zip(std::mem::take(objects))
        .zip(std::mem::take(children))
    {
        if let Some(parent) = node.parent {
            // 采集按父节点先于子节点的顺序保存，丢弃一行也会丢弃该行的整个分支。
            if lists.contains(&parent) || mapping[parent].is_none() {
                continue;
            }
            node.parent = mapping[parent];
        }
        let id = snapshot.nodes.len();
        let is_list = lists.contains(&node.id);
        mapping[node.id] = Some(id);
        node.id = id;
        snapshot.nodes.push(node);
        objects.push(object);
        children.push(if is_list { Vec::new() } else { old_children });
    }
}

async fn refresh_ancestor_geometry(
    captured: &mut Captured,
    controls: &[(usize, &str)],
    frame: usize,
) -> Result<(), ReadError> {
    let mut refreshed = HashSet::from([frame]);
    for &(id, _) in controls.iter().skip(1) {
        let mut parent = captured.snapshot.nodes[id].parent;
        while let Some(id) = parent {
            if !refreshed.insert(id) {
                break;
            }
            let old = &captured.snapshot.nodes[id];
            let live = object::refresh_visible_node(
                &captured.bus,
                &captured.objects[id],
                old,
                "layout_ancestor",
            )
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            .ok_or(ReadError::IncompleteSnapshot)?;
            parent = live.parent;
            captured.snapshot.nodes[id] = live;
        }
    }
    Ok(())
}

async fn read_rows(
    captured: &mut Captured,
    id: usize,
    limit: Option<usize>,
) -> Result<usize, ReadError> {
    let body = limit.is_some();
    let list = if body { "messages" } else { "sidebar" };
    let container = captured.objects[id].clone();
    let children = object::read_children(&captured.bus, &container, list)
        .await
        .map_err(|_| ReadError::IncompleteSnapshot)?;
    if children.len() > MAX_NODES.saturating_sub(captured.snapshot.nodes.len()) {
        return Err(ReadError::IncompleteSnapshot);
    }
    let mut seen = HashSet::new();
    let unique: Vec<_> = children
        .iter()
        .filter(|child| !child.is_null() && seen.insert(*child))
        .collect();
    let mut ordered = unique;
    if body {
        ordered.reverse();
    }
    let mut sampled = Vec::new();
    for child in ordered {
        let index = captured.snapshot.nodes.len() + sampled.len();
        let node = if body {
            object::read_message_row(&captured.bus, child, index, id).await
        } else {
            object::read_node_properties(
                &captured.bus,
                child,
                index,
                Some(id),
                false,
                "sidebar_row",
            )
            .await
            .map(|row| row.map(|(node, _)| node))
        };
        if let Some(node) = node.map_err(|_| ReadError::IncompleteSnapshot)? {
            sampled.push((node, child.clone()));
            // One extra valid row preserves `limited`; non-row objects do not consume the budget.
            if limit.is_some_and(|n| sampled.len() > n) {
                break;
            }
        }
    }
    let rows = sampled.len();
    if body {
        sampled.reverse();
    }
    for (mut node, child) in sampled {
        node.id = captured.snapshot.nodes.len();
        captured.snapshot.nodes.push(node);
        captured.objects.push(child);
        captured.children.push(Vec::new());
    }
    captured.message_limit = limit.filter(|&n| rows > n);
    if object::read_children(&captured.bus, &container, list)
        .await
        .map_err(|_| ReadError::IncompleteSnapshot)?
        != children
    {
        return Err(ReadError::IncompleteSnapshot);
    }
    captured.children[id] = children;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{draft, wechat::ConversationTarget};
    use atspi::ObjectRefOwned;

    #[test]
    fn rebuilding_list_rows_keeps_the_containers_and_chat_controls() {
        for (json, name) in [
            (
                include_str!("../../../../tests/fixtures/visible-friend.json"),
                "示例好友",
            ),
            (
                include_str!("../../../../tests/fixtures/visible-group.json"),
                "示例群聊",
            ),
        ] {
            let mut snapshot: UiSnapshot = serde_json::from_str(json).unwrap();
            let old = Anchors::locate(&snapshot).unwrap();
            let old_sidebar = wechat::navigation::sidebar(&snapshot).unwrap().id;
            let rows: Vec<_> = snapshot
                .nodes
                .iter()
                .filter(|node| node.parent == Some(old_sidebar))
                .cloned()
                .collect();
            let root = ObjectRefOwned::from_static_str_unchecked(":1.1", "/root");
            let sidebar = ObjectRefOwned::from_static_str_unchecked(":1.1", "/sidebar");
            let messages = ObjectRefOwned::from_static_str_unchecked(":1.1", "/messages");
            let mut objects = vec![root; snapshot.nodes.len()];
            objects[old_sidebar] = sidebar.clone();
            objects[old.messages] = messages.clone();
            let mut children = vec![Vec::new(); snapshot.nodes.len()];
            children[old.messages] = vec![messages.clone()];
            remove_descendants(
                &mut snapshot,
                &mut objects,
                &mut children,
                &[old_sidebar, old.messages],
            );
            let anchors = Anchors::locate(&snapshot).unwrap();
            let sidebar_id = wechat::navigation::sidebar(&snapshot).unwrap().id;
            assert_eq!(objects[anchors.messages], messages);
            assert_eq!(objects[sidebar_id], sidebar);
            assert!(children[anchors.messages].is_empty());
            assert!(snapshot.nodes.iter().all(|node| {
                snapshot.node(node.id).is_some()
                    && node
                        .parent
                        .is_none_or(|parent| snapshot.node(parent).is_some())
                    && node.parent != Some(anchors.messages)
                    && node.parent != Some(sidebar_id)
            }));
            for mut row in rows {
                row.parent = Some(sidebar_id);
                row.id = snapshot.nodes.len();
                snapshot.nodes.push(row);
            }
            assert!(
                draft::prepare(&snapshot, &ConversationTarget::Name { name: name.into() }).is_ok()
            );
            snapshot.nodes[sidebar_id].state.visible = false;
            assert_eq!(
                Anchors::locate(&snapshot).unwrap().messages,
                anchors.messages
            );
        }
    }
}
