// SPDX-License-Identifier: MIT
//! 只保存定位关系。每轮替换列表子项，并重新编号，旧行不能混入新增消息计数。
use crate::{
    error::ReadError,
    model::{MAX_DEPTH, MAX_NODES, UiNode, UiSnapshot},
    wechat,
};
use std::collections::{BTreeSet, HashMap, HashSet};

pub(crate) struct Regions {
    pub root: usize,
    pub editor: usize,
    pub chats: usize,
    pub messages: usize,
    pub buttons: Vec<usize>,
    base: BTreeSet<usize>,
    controls: BTreeSet<usize>,
}

fn ancestors(snapshot: &UiSnapshot, id: usize, out: &mut BTreeSet<usize>) -> Result<(), ReadError> {
    let mut current = Some(id);
    for _ in 0..=snapshot.nodes.len() {
        let Some(id) = current else {
            return Ok(());
        };
        let node = snapshot.node(id).ok_or(ReadError::IncompleteSnapshot)?;
        if !out.insert(id) {
            return Ok(());
        }
        current = node.parent;
    }
    Err(ReadError::IncompleteSnapshot)
}

impl Regions {
    pub(crate) fn new(snapshot: &UiSnapshot) -> Result<Self, ReadError> {
        let c = wechat::current_conversation(snapshot)?;
        let chats: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|n| {
                n.role == "list"
                    && ["会话", "Chats"].contains(&n.name.as_str())
                    && snapshot.is_visible(n)
            })
            .collect();
        let [chats] = chats.as_slice() else {
            return Err(ReadError::AmbiguousConversation);
        };
        let roots: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|n| n.parent.is_none() && n.role == "application")
            .collect();
        let [root] = roots.as_slice() else {
            return Err(ReadError::IncompleteSnapshot);
        };
        let frame = snapshot
            .frame_of(c.editor)
            .ok_or(ReadError::IncompleteSnapshot)?;
        let area = c.editor.bounds.ok_or(ReadError::SendControlUnavailable)?;
        let buttons: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|n| {
                n.role == "button"
                    && ["发送", "Send"].contains(&n.name.as_str())
                    && snapshot.is_visible(n)
                    && snapshot.frame_of(n) == Some(frame)
                    && n.bounds.is_some_and(|b| b.y >= area.y)
            })
            .map(|n| n.id)
            .collect();
        let mut base = BTreeSet::new();
        for id in [c.editor.id, c.list.id, chats.id] {
            ancestors(snapshot, id, &mut base)?;
        }
        for n in &snapshot.nodes {
            if n.role == "label" && n.name == c.editor.name && snapshot.frame_of(n) == Some(frame) {
                ancestors(snapshot, n.id, &mut base)?;
            }
        }
        let mut controls = base.clone();
        for id in &buttons {
            ancestors(snapshot, *id, &mut controls)?;
        }
        Ok(Self {
            root: root.id,
            editor: c.editor.id,
            chats: chats.id,
            messages: c.list.id,
            buttons,
            base,
            controls,
        })
    }
    pub(crate) fn anchors(&self, planning: bool) -> impl Iterator<Item = usize> + '_ {
        (if planning { &self.controls } else { &self.base })
            .iter()
            .copied()
    }
}

pub(crate) fn assemble(
    seed: &UiSnapshot,
    fresh: HashMap<usize, UiNode>,
    lists: [(usize, Vec<UiNode>); 2],
    captured_at: u64,
    elapsed_ms: u64,
) -> Result<UiSnapshot, ReadError> {
    let list_ids: HashSet<_> = lists.iter().map(|(id, _)| *id).collect();
    let mut removed = HashSet::new();
    for n in &seed.nodes {
        let mut parent = n.parent;
        for step in 0..=seed.nodes.len() {
            let Some(id) = parent else {
                break;
            };
            if list_ids.contains(&id) {
                removed.insert(n.id);
                break;
            }
            parent = seed.node(id).ok_or(ReadError::IncompleteSnapshot)?.parent;
            if step == seed.nodes.len() {
                return Err(ReadError::IncompleteSnapshot);
            }
        }
    }
    let mut nodes = Vec::new();
    let mut mapping = HashMap::new();
    for old in &seed.nodes {
        if removed.contains(&old.id) {
            continue;
        }
        let mut n = fresh.get(&old.id).unwrap_or(old).clone();
        mapping.insert(old.id, nodes.len());
        n.id = nodes.len();
        nodes.push(n);
    }
    for n in &mut nodes {
        n.parent = n
            .parent
            .map(|p| {
                mapping
                    .get(&p)
                    .copied()
                    .ok_or(ReadError::IncompleteSnapshot)
            })
            .transpose()?;
    }
    for (parent, rows) in lists {
        let parent = *mapping.get(&parent).ok_or(ReadError::IncompleteSnapshot)?;
        for mut row in rows {
            row.id = nodes.len();
            row.parent = Some(parent);
            nodes.push(row);
        }
    }
    if nodes.len() > MAX_NODES {
        return Err(ReadError::IncompleteSnapshot);
    }
    for n in &nodes {
        let mut parent = n.parent;
        let mut depth = 0;
        while let Some(id) = parent {
            depth += 1;
            if depth > MAX_DEPTH {
                return Err(ReadError::IncompleteSnapshot);
            }
            parent = nodes.get(id).ok_or(ReadError::IncompleteSnapshot)?.parent;
        }
    }
    let mut snapshot = seed.clone();
    snapshot.nodes = nodes;
    snapshot.captured_at_unix_ms = captured_at;
    snapshot.elapsed_ms = elapsed_ms;
    snapshot.observation = None;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send;
    fn rows(s: &UiSnapshot, id: usize) -> Vec<UiNode> {
        s.nodes
            .iter()
            .filter(|n| n.parent == Some(id))
            .cloned()
            .collect()
    }
    #[test]
    fn refreshed_rows_replace_old_rows_and_keep_valid_parent_ids() {
        let (before, target, text) = send::tests::prepared();
        let r = Regions::new(&before).unwrap();
        let baseline = send::plan(&before, &target, &text).unwrap();
        let mut after = before.clone();
        send::tests::empty_editor(&mut after);
        send::tests::append_row(&mut after, &text);
        let fresh = HashMap::from([(r.editor, after.nodes[r.editor].clone())]);
        let result = assemble(
            &before,
            fresh,
            [
                (r.chats, rows(&after, r.chats)),
                (r.messages, rows(&after, r.messages)),
            ],
            100,
            1,
        )
        .unwrap();
        for (id, n) in result.nodes.iter().enumerate() {
            assert_eq!(n.id, id);
            if let Some(parent) = n.parent {
                assert!(result.node(parent).is_some());
            }
        }
        assert_eq!(result.captured_at_unix_ms, 100);
        assert!(send::candidate(&result, &target, &text, &baseline).is_ok());
    }
    #[test]
    fn old_matching_rows_cannot_be_double_counted_as_new_messages() {
        let (mut before, target, text) = send::tests::prepared();
        send::tests::append_row(&mut before, &text);
        let r = Regions::new(&before).unwrap();
        let baseline = send::plan(&before, &target, &text).unwrap();
        let mut after = before.clone();
        send::tests::empty_editor(&mut after);
        let result = assemble(
            &before,
            HashMap::from([(r.editor, after.nodes[r.editor].clone())]),
            [
                (r.chats, rows(&after, r.chats)),
                (r.messages, rows(&after, r.messages)),
            ],
            100,
            1,
        )
        .unwrap();
        assert!(send::candidate(&result, &target, &text, &baseline).is_err());
    }
    #[test]
    fn anchor_plan_includes_controls_and_ancestors_but_not_message_rows() {
        let (s, _, _) = send::tests::prepared();
        let r = Regions::new(&s).unwrap();
        let selected: BTreeSet<_> = r.anchors(true).collect();
        assert!(selected.contains(&r.root));
        assert!(
            selected.contains(&r.editor)
                && selected.contains(&r.messages)
                && selected.contains(&r.chats)
        );
        assert!(r.buttons.iter().all(|id| selected.contains(id)));
        assert!(
            s.nodes
                .iter()
                .filter(|n| n.parent == Some(r.messages))
                .all(|n| !selected.contains(&n.id))
        );
        for id in &selected {
            if let Some(parent) = s.nodes[*id].parent {
                assert!(selected.contains(&parent));
            }
        }
    }

    #[test]
    fn regional_snapshots_keep_the_original_capture_limits() {
        let (s, _, _) = send::tests::prepared();
        let r = Regions::new(&s).unwrap();
        let row = rows(&s, r.messages).remove(0);
        assert!(
            assemble(
                &s,
                HashMap::new(),
                [
                    (r.chats, rows(&s, r.chats)),
                    (r.messages, vec![row; MAX_NODES + 1])
                ],
                100,
                1
            )
            .is_err()
        );
    }
}
