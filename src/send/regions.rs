// SPDX-License-Identifier: MIT
//! 保存点击前需要重新核对的窗口、输入框和按钮定位。
use crate::{error::ReadError, model::UiSnapshot, wechat};

pub(crate) struct Regions {
    pub root: usize,
    pub editor: usize,
    pub frame: usize,
    pub buttons: Vec<usize>,
}

impl Regions {
    pub(crate) fn new(snapshot: &UiSnapshot) -> Result<Self, ReadError> {
        let c = wechat::current_conversation(snapshot)?;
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
        Ok(Self {
            root: root.id,
            editor: c.editor.id,
            frame,
            buttons,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send;

    #[test]
    fn cached_locators_point_to_the_planned_window_and_button() {
        let (snapshot, target, text) = send::tests::prepared();
        let region = Regions::new(&snapshot).unwrap();
        let planned = send::plan(&snapshot, &target, &text).unwrap();
        let [button] = region.buttons.as_slice() else {
            panic!("expected the draft window's send button");
        };
        assert_eq!(snapshot.nodes[region.root].role, "application");
        assert_eq!(region.editor, planned.editor.node_id);
        assert_eq!(
            snapshot.nodes[region.frame].bounds,
            Some(planned.button.frame)
        );
        assert_eq!(snapshot.nodes[*button].bounds, Some(planned.button.bounds));
    }
}
