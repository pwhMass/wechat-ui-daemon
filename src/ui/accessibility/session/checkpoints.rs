// SPDX-License-Identifier: MIT
use super::super::{capture::Captured, object};
use crate::{
    error::ReadError,
    model::{Rect, UiNode, UiSnapshot, UiState},
    telemetry,
    ui::{
        invalidation::{Invalidation, WindowRevision},
        x11::FocusedWindow,
    },
    wechat,
};
use atspi::{
    ObjectRefOwned,
    zbus::{self, Connection},
};
use std::{sync::Arc, time::Instant};

#[derive(Clone, Copy)]
enum Kind {
    Application,
    Window,
    Editor,
    Messages,
}

enum Check {
    Application(Vec<ObjectRefOwned>),
    Window {
        state: UiState,
        bounds: Rect,
    },
    Editor {
        visible: bool,
        name: String,
    },
    Messages {
        visible: bool,
        bounds: Rect,
        children: Vec<ObjectRefOwned>,
    },
}

impl Check {
    fn matches(&self, old: &UiNode, children: &[ObjectRefOwned]) -> bool {
        match self {
            Self::Application(current) => current == children,
            Self::Window { state, bounds } => {
                state.visible && state.showing && !state.defunct && old.bounds == Some(*bounds)
            }
            Self::Editor { visible, name } => *visible && !old.name_truncated && *name == old.name,
            Self::Messages {
                visible,
                bounds,
                children: current,
            } => *visible && old.bounds == Some(*bounds) && current == children,
        }
    }
}

async fn read(bus: &Connection, object: &ObjectRefOwned, kind: Kind) -> Result<Check, zbus::Error> {
    let control = match kind {
        Kind::Application => "application_root",
        Kind::Window => "window",
        Kind::Editor => "editor",
        Kind::Messages => "messages",
    };
    let proxy = object::accessible_proxy(bus, object).await?;
    // 应用根只比较窗口引用，不递归展开或探测所有隐藏子项。
    if matches!(kind, Kind::Application) {
        return Ok(Check::Application(
            telemetry::node_call_on(
                control,
                "Accessible.GetChildren",
                proxy.inner(),
                proxy.get_children(),
            )
            .await?,
        ));
    }
    let state = object::read_state(&proxy, control).await?;
    let visible = state.visible && state.showing && !state.defunct;
    if matches!(kind, Kind::Editor) {
        return Ok(Check::Editor {
            visible,
            name: telemetry::node_call_on(control, "Accessible.Name", proxy.inner(), proxy.name())
                .await?,
        });
    }
    let bounds = object::read_screen_bounds(bus, object, control).await?;
    Ok(match kind {
        Kind::Window => Check::Window { state, bounds },
        Kind::Messages => Check::Messages {
            visible,
            bounds,
            children: telemetry::node_call_on(
                control,
                "Accessible.GetChildren",
                proxy.inner(),
                proxy.get_children(),
            )
            .await?,
        },
        Kind::Application | Kind::Editor => unreachable!(),
    })
}

fn plan(snapshot: &UiSnapshot) -> Result<[(usize, Kind); 4], ReadError> {
    let conversation = wechat::current_conversation(snapshot)?;
    let roots: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| n.role == "application" && n.parent.is_none())
        .collect();
    let [root] = roots.as_slice() else {
        return Err(ReadError::IncompleteSnapshot);
    };
    let frame = snapshot
        .frame_of(conversation.list)
        .ok_or(ReadError::IncompleteSnapshot)?;
    Ok([
        (root.id, Kind::Application),
        (frame, Kind::Window),
        (conversation.editor.id, Kind::Editor),
        (conversation.list.id, Kind::Messages),
    ])
}

pub(super) async fn refresh(captured: &Captured) -> Result<UiSnapshot, ReadError> {
    let started = Instant::now();
    let selected = plan(&captured.snapshot)?;
    for (id, kind) in selected {
        let node = captured
            .snapshot
            .node(id)
            .ok_or(ReadError::IncompleteSnapshot)?;
        let check = read(&captured.bus, &captured.objects[id], kind)
            .await
            .map_err(|_| ReadError::IncompleteSnapshot)?;
        if !check.matches(node, &captured.children[id]) {
            return Err(ReadError::IncompleteSnapshot);
        }
    }
    // 主动接受“关键节点相同 => 消息未变”的假设，不读取正文、标题、侧栏或祖先链。
    // 复用时保留消息采集时间，不能把本次检查时间冒充为正文的实时读取时间。
    let mut snapshot = captured.snapshot.clone();
    snapshot.elapsed_ms = started.elapsed().as_millis() as u64;
    telemetry::region_stats(selected.len());
    Ok(snapshot)
}

pub(super) async fn check_window(captured: &Captured) -> Result<([usize; 2], UiState), ReadError> {
    // 草稿会改变输入区和消息视口，写入后不能要求整个消息列表布局不变。
    // 此处只检查应用窗口引用、主窗口可见性及几何，编辑框另行实时读取。
    let [app, frame, ..] = plan(&captured.snapshot)?;
    let check = |(id, kind): (usize, Kind)| async move {
        let check = read(&captured.bus, &captured.objects[id], kind)
            .await
            .map_err(|_| ReadError::DraftEditorUnavailable)?;
        if !check.matches(&captured.snapshot.nodes[id], &captured.children[id]) {
            return Err(ReadError::DraftEditorUnavailable);
        }
        Ok(check)
    };
    check(app).await?;
    let Check::Window { state, .. } = check(frame).await? else {
        unreachable!()
    };
    Ok(([app.0, frame.0], state))
}

/// 只在当前发送命令内复用。写入及聚焦会改变正文和焦点，因此单独跟踪窗口变化。
pub(in crate::ui) struct CheckedWindow {
    revision: WindowRevision,
    root: ObjectRefOwned,
    frame: ObjectRefOwned,
    bounds: Option<Rect>,
    pub(super) state: UiState,
    x11_window: Option<FocusedWindow>,
}

impl CheckedWindow {
    pub(super) fn new(
        captured: &Captured,
        [root, frame]: [usize; 2],
        state: UiState,
        revision: WindowRevision,
        x11_window: Option<FocusedWindow>,
    ) -> Self {
        Self {
            revision,
            root: captured.objects[root].clone(),
            frame: captured.objects[frame].clone(),
            bounds: captured.snapshot.nodes[frame].bounds,
            state,
            x11_window,
        }
    }

    pub(super) fn is_current(&self) -> bool {
        self.revision.is_current()
    }

    pub(in crate::ui) fn into_click_check(self) -> Option<(FocusedWindow, WindowRevision)> {
        self.x11_window.map(|window| (window, self.revision))
    }

    pub(in crate::ui) fn matches_focus(&self, focused: FocusedWindow) -> bool {
        self.x11_window == Some(focused)
    }

    pub(super) fn matches(
        &self,
        invalidation: &Arc<Invalidation>,
        root: &ObjectRefOwned,
        frame: &ObjectRefOwned,
        bounds: Option<Rect>,
    ) -> bool {
        self.revision.belongs_to(invalidation)
            && &self.root == root
            && &self.frame == frame
            && self.bounds == bounds
            && self.state.enabled
            && self.is_current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn fixture() -> UiSnapshot {
        serde_json::from_str(include_str!(
            "../../../../tests/fixtures/visible-friend.json"
        ))
        .unwrap()
    }

    #[test]
    fn checked_window_is_bound_to_the_connection_objects_and_geometry() {
        let invalidation = Arc::new(Invalidation::default());
        invalidation.events_healthy.store(true, Ordering::Release);
        invalidation.geometry_healthy.store(true, Ordering::Release);
        let root = ObjectRefOwned::from_static_str_unchecked(":1.5", "/root");
        let frame = ObjectRefOwned::from_static_str_unchecked(":1.5", "/frame");
        let bounds = Some(Rect {
            x: 0,
            y: 0,
            width: 400,
            height: 400,
        });
        let checked = CheckedWindow {
            revision: invalidation.window_revision(),
            root: root.clone(),
            frame: frame.clone(),
            bounds,
            x11_window: None,
            state: UiState {
                enabled: true,
                ..UiState::default()
            },
        };

        assert!(checked.matches(&invalidation, &root, &frame, bounds));
        assert!(!checked.matches(&Arc::new(Invalidation::default()), &root, &frame, bounds));
        assert!(!checked.matches(&invalidation, &root, &root, bounds));
        assert!(!checked.matches(&invalidation, &root, &frame, None));
        invalidation.changed();
        assert!(checked.matches(&invalidation, &root, &frame, bounds));
        invalidation.window_changed();
        assert!(!checked.matches(&invalidation, &root, &frame, bounds));
    }

    #[test]
    fn plan_only_checks_four_anchors_and_excludes_message_rows() {
        let s = fixture();
        let selected = plan(&s).unwrap();
        assert_eq!(
            selected.map(|(id, _)| s.nodes[id].role.as_str()),
            ["application", "frame", "text", "list"]
        );
        let list = wechat::current_conversation(&s).unwrap().list;
        assert!(
            s.nodes
                .iter()
                .any(|n| n.parent == Some(list.id) && n.role == "list item")
        );
        assert!(
            selected
                .iter()
                .all(|(id, _)| s.nodes[*id].parent != Some(list.id))
        );
    }

    #[test]
    fn changed_chat_hidden_anchor_or_geometry_requires_rebuild() {
        let s = fixture();
        let c = wechat::current_conversation(&s).unwrap();
        assert!(
            Check::Editor {
                visible: true,
                name: c.editor.name.clone()
            }
            .matches(c.editor, &[])
        );
        assert!(
            !Check::Editor {
                visible: true,
                name: "other".into()
            }
            .matches(c.editor, &[])
        );
        assert!(
            !Check::Editor {
                visible: false,
                name: c.editor.name.clone()
            }
            .matches(c.editor, &[])
        );
        let bounds = c.list.bounds.unwrap();
        assert!(
            Check::Messages {
                visible: true,
                bounds,
                children: vec![]
            }
            .matches(c.list, &[])
        );
        assert!(
            !Check::Messages {
                visible: true,
                bounds: Rect {
                    y: bounds.y + 1,
                    ..bounds
                },
                children: vec![]
            }
            .matches(c.list, &[])
        );
        assert!(
            !Check::Messages {
                visible: false,
                bounds,
                children: vec![]
            }
            .matches(c.list, &[])
        );
    }

    #[test]
    fn window_and_message_reference_order_must_match() {
        let s = fixture();
        let c = wechat::current_conversation(&s).unwrap();
        let a = ObjectRefOwned::from_static_str_unchecked(":1.1", "/a");
        let b = ObjectRefOwned::from_static_str_unchecked(":1.1", "/b");
        let children = vec![a.clone(), b.clone()];
        assert!(Check::Application(children.clone()).matches(&s.nodes[0], &children));
        assert!(!Check::Application(vec![a.clone()]).matches(&s.nodes[0], &children));
        assert!(
            !Check::Messages {
                visible: true,
                bounds: c.list.bounds.unwrap(),
                children: vec![b, a]
            }
            .matches(c.list, &children)
        );
    }
}
