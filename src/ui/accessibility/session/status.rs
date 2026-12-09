// SPDX-License-Identifier: MIT
//! Main-window status owns only its key references, never the message-body cache.
use super::super::{
    capture::{Captured, now_ms},
    object,
};
use crate::{
    login::{self, LoginState, LoginStatus},
    model::{Rect, UiNode},
    telemetry,
    ui::invalidation::WindowRevision,
};
use atspi::{ObjectRefOwned, zbus::Connection};

#[derive(Default)]
pub(super) struct StatusRegion {
    controls: Option<Controls>,
}
struct Controls {
    bus: Connection,
    root: ObjectRefOwned,
    roots: Vec<ObjectRefOwned>,
    frame: ObjectRefOwned,
    frame_bounds: Rect,
    frame_name: String,
    main: [(ObjectRefOwned, String, &'static str, bool); 2],
    revision: WindowRevision,
}

impl StatusRegion {
    pub(super) fn clear(&mut self) {
        self.controls = None;
    }
    pub(super) fn remember(&mut self, captured: &Captured, revision: WindowRevision) {
        self.controls = (|| {
            if login::status(&captured.snapshot).state != LoginState::LoggedIn {
                return None;
            }
            let snapshot = &captured.snapshot;
            let frame = snapshot
                .nodes
                .iter()
                .find(|n| n.role == "frame" && snapshot.is_visible(n))?;
            let root = frame.parent?;
            if snapshot.nodes[root].role != "application" {
                return None;
            }
            let unique = |predicate: fn(&UiNode) -> bool| {
                let mut nodes = snapshot.nodes.iter().filter(|n| {
                    predicate(n) && snapshot.is_visible(n) && snapshot.frame_of(n) == Some(frame.id)
                });
                let first = nodes.next()?;
                nodes.next().is_none().then_some(first)
            };
            let sidebar = unique(crate::wechat::navigation::is_sidebar)?;
            let search = unique(|n| {
                n.role == "text"
                    && n.state.editable
                    && ["搜索", "Search"].contains(&n.name.as_str())
            })?;
            Some(Controls {
                bus: captured.bus.clone(),
                root: captured.objects[root].clone(),
                roots: captured.children[root].clone(),
                frame: captured.objects[frame.id].clone(),
                frame_bounds: frame.bounds?,
                frame_name: frame.name.clone(),
                main: [
                    (
                        captured.objects[sidebar.id].clone(),
                        sidebar.name.clone(),
                        "status_sidebar",
                        false,
                    ),
                    (
                        captured.objects[search.id].clone(),
                        search.name.clone(),
                        "status_search",
                        true,
                    ),
                ],
                revision,
            })
        })();
    }
    pub(super) async fn checked(&self) -> Option<LoginStatus> {
        let c = self.controls.as_ref()?;
        if c.bus.is_closed() || !c.revision.is_current() {
            return None;
        }
        telemetry::Context::current().capture_path("status_keys", "main_window");
        let current = object::read_children(&c.bus, &c.root, "application_root")
            .await
            .ok()?;
        if current != c.roots {
            return None;
        }
        let frame = object::accessible_proxy(&c.bus, &c.frame).await.ok()?;
        let state = object::read_state(&frame, "window").await.ok()?;
        if !state.visible || !state.showing || state.defunct {
            return None;
        }
        if object::read_screen_bounds(&c.bus, &c.frame, "window")
            .await
            .ok()?
            != c.frame_bounds
            || object::read_name(&c.bus, &c.frame, "window").await.ok()? != c.frame_name
        {
            return None;
        }
        for (reference, name, control, editable) in &c.main {
            let proxy = object::accessible_proxy(&c.bus, reference).await.ok()?;
            let state = object::read_state(&proxy, control).await.ok()?;
            if !state.visible
                || !state.showing
                || state.defunct
                || (*editable && !state.editable)
                || object::read_name(&c.bus, reference, control).await.ok()? != *name
            {
                return None;
            }
        }
        if !c.revision.is_current() || c.bus.is_closed() {
            return None;
        }
        telemetry::region_stats(4);
        Some(LoginStatus {
            state: LoginState::LoggedIn,
            source: "ui",
            captured_at_unix_ms: now_ms(),
            can_start: false,
            qr_available: false,
        })
    }
}
