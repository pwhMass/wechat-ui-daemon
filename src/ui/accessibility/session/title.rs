// SPDX-License-Identifier: MIT
//! Qt can replace the title branch while retaining the editor and message list.
use super::super::{capture::Captured, object};
use crate::{error::ReadError, telemetry};

/// Usually one Name read is sufficient: the serialized command already checked the
/// window and editor. A changed title is repaired within a small ancestor branch.
pub(super) async fn refresh(
    captured: &mut Captured,
    title: usize,
    editor: usize,
) -> Result<(), ReadError> {
    let expected = captured.snapshot.nodes[editor].name.clone();
    if !captured.snapshot.nodes[editor].name_truncated
        && object::read_name(&captured.bus, &captured.objects[title], "chat_title")
            .await
            .ok()
            .as_deref()
            == Some(expected.as_str())
    {
        captured.snapshot.nodes[title].name = expected;
        captured.snapshot.nodes[title].name_truncated = false;
        return Ok(());
    }
    // Keep the uncommon subtree walker out of every caller's inline future.
    Box::pin(telemetry::measure("repair_chat_title", async {
        let id = repair_root(&captured.snapshot, title).ok_or(ReadError::IncompleteSnapshot)?;
        let old = &captured.snapshot.nodes[id];
        let Ok(Some((fresh, _))) = object::read_node_properties(
            &captured.bus,
            &captured.objects[id],
            id,
            old.parent,
            false,
            "title_parent",
        )
        .await
        else {
            return Err(ReadError::IncompleteSnapshot);
        };
        let mut candidate = captured.clone();
        // Compact the old branch so repeated switches do not accumulate stale labels.
        let reference = candidate.objects[id].clone();
        super::conversation_access::remove_descendants(
            &mut candidate.snapshot,
            &mut candidate.objects,
            &mut candidate.children,
            &[id],
        );
        let id = candidate
            .objects
            .iter()
            .position(|o| o == &reference)
            .ok_or(ReadError::IncompleteSnapshot)?;
        candidate.snapshot.nodes[id] = crate::model::UiNode { id, ..fresh };
        if expand(&mut candidate, id).await.is_ok()
            && super::conversation_access::Anchors::locate(&candidate.snapshot).is_ok()
        {
            *captured = candidate;
            return Ok(());
        }
        Err(ReadError::IncompleteSnapshot)
    }))
    .await
}

fn repair_root(snapshot: &crate::model::UiSnapshot, title: usize) -> Option<usize> {
    let mut ancestor = snapshot.nodes[title].parent;
    let mut boundary = None;
    // In real Qt layouts several nested title wrappers disappear together. Choose
    // the outermost title-only branch in memory, instead of probing each dead wrapper.
    for _ in 0..crate::model::MAX_DEPTH {
        let Some(id) = ancestor else { break };
        let old = &snapshot.nodes[id];
        if ["application", "frame", "list", "text"].contains(&old.role.as_str())
            || snapshot
                .nodes
                .iter()
                .any(|n| (n.role == "list" || n.state.editable) && within(snapshot, n.id, id))
        {
            break;
        }
        boundary = Some(id);
        ancestor = old.parent;
    }
    boundary
}

fn within(snapshot: &crate::model::UiSnapshot, mut id: usize, ancestor: usize) -> bool {
    for _ in 0..snapshot.nodes.len() {
        if id == ancestor {
            return true;
        }
        let Some(parent) = snapshot.nodes[id].parent else {
            return false;
        };
        id = parent;
    }
    false
}

async fn expand(captured: &mut Captured, root: usize) -> Result<(), ReadError> {
    let mut stack = vec![(root, 0)];
    let initial = captured.snapshot.nodes.len();
    let mut seen = std::collections::HashSet::from([captured.objects[root].clone()]);
    while let Some((parent, depth)) = stack.pop() {
        if depth >= 12 {
            return Err(ReadError::IncompleteSnapshot);
        }
        let children =
            object::read_children(&captured.bus, &captured.objects[parent], "title_parent")
                .await
                .map_err(|_| ReadError::IncompleteSnapshot)?;
        if children.len() > 32 {
            return Err(ReadError::IncompleteSnapshot);
        }
        captured.children[parent] = children.clone();
        for child in children {
            if child.is_null() || !seen.insert(child.clone()) {
                continue;
            }
            if captured.snapshot.nodes.len() - initial >= 32
                || captured.snapshot.nodes.len() >= crate::model::MAX_NODES
            {
                return Err(ReadError::IncompleteSnapshot);
            }
            let id = captured.snapshot.nodes.len();
            let Some((node, _)) = object::read_node_properties(
                &captured.bus,
                &child,
                id,
                Some(parent),
                false,
                "title_candidate",
            )
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?
            else {
                continue;
            };
            if node.state.editable
                || !["label", "panel", "filler", "button"].contains(&node.role.as_str())
            {
                return Err(ReadError::IncompleteSnapshot);
            }
            if node.role != "button" {
                stack.push((id, depth + 1));
            }
            captured.snapshot.nodes.push(node);
            captured.objects.push(child);
            captured.children.push(Vec::new());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repair_boundary_distinguishes_title_branch_from_chat_pane() {
        let snapshot: crate::model::UiSnapshot = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/visible-group.json"
        ))
        .unwrap();
        let anchors = super::super::conversation_access::Anchors::locate(&snapshot).unwrap();
        // All editable/list controls must stay outside a repairable title branch.
        let chat = crate::wechat::current_conversation(&snapshot).unwrap();
        let title = snapshot
            .nodes
            .iter()
            .find(|n| n.role == "label" && n.name == chat.editor.name)
            .unwrap();
        assert!(!within(&snapshot, chat.editor.id, title.id));
        assert!(!within(&snapshot, chat.list.id, title.id));
        let frame = snapshot.frame_of(chat.editor).unwrap();
        assert!(within(&snapshot, chat.editor.id, frame));
        let boundary = repair_root(&snapshot, title.id).unwrap();
        assert!(within(&snapshot, title.id, boundary));
        assert!(!within(&snapshot, chat.editor.id, boundary));
        assert!(!within(&snapshot, chat.list.id, boundary));
        let _ = anchors;
    }
}
