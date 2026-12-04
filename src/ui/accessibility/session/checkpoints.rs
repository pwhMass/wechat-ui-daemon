// SPDX-License-Identifier: MIT
use super::super::capture::Captured;
use crate::{
    error::ReadError,
    model::{Rect, UiNode, UiSnapshot},
    telemetry, wechat,
};
use atspi::{
    CoordType, ObjectRefOwned, State,
    proxy::{accessible::AccessibleProxy, component::ComponentProxy},
    zbus::{self, Connection, proxy::CacheProperties},
};
use std::time::Instant;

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
        visible: bool,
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
            Self::Window { visible, bounds } => *visible && old.bounds == Some(*bounds),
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
    let proxy = AccessibleProxy::builder(bus)
        .destination(
            object
                .name()
                .ok_or(zbus::Error::Failure("missing owner".into()))?
                .as_str(),
        )?
        .path(object.path().as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    // 应用根只比较窗口引用，不递归展开或探测所有隐藏子项。
    if matches!(kind, Kind::Application) {
        return Ok(Check::Application(
            telemetry::node_call(proxy.get_children()).await?,
        ));
    }
    let states = telemetry::node_call(proxy.get_state()).await?;
    let visible = states.contains(State::Visible)
        && states.contains(State::Showing)
        && !states.contains(State::Defunct);
    if matches!(kind, Kind::Editor) {
        return Ok(Check::Editor {
            visible,
            name: telemetry::node_call(proxy.name()).await?,
        });
    }
    let component = ComponentProxy::builder(bus)
        .destination(object.name().unwrap().as_str())?
        .path(object.path().as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let (x, y, width, height) =
        telemetry::node_call(component.get_extents(CoordType::Screen)).await?;
    let bounds = Rect {
        x,
        y,
        width,
        height,
    };
    Ok(match kind {
        Kind::Window => Check::Window { visible, bounds },
        Kind::Messages => Check::Messages {
            visible,
            bounds,
            children: telemetry::node_call(proxy.get_children()).await?,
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

pub(super) async fn check_window(captured: &Captured) -> Result<(), ReadError> {
    // 草稿会改变输入区和消息视口，写入后不能要求整个消息列表布局不变。
    // 此处只检查应用窗口引用、主窗口可见性及几何，编辑框另行实时读取。
    for (id, kind) in plan(&captured.snapshot)?.into_iter().take(2) {
        let check = read(&captured.bus, &captured.objects[id], kind)
            .await
            .map_err(|_| ReadError::DraftEditorUnavailable)?;
        if !check.matches(&captured.snapshot.nodes[id], &captured.children[id]) {
            return Err(ReadError::DraftEditorUnavailable);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> UiSnapshot {
        serde_json::from_str(include_str!(
            "../../../../tests/fixtures/visible-friend.json"
        ))
        .unwrap()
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
