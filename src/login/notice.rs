// SPDX-License-Identifier: MIT
//! Only the exact notice observed on the supported Linux client is acknowledged.
use super::{LoginState, status};
use crate::{model::UiSnapshot, ui::Target};

const ERROR: &str = "登录出现错误，请你重新登录。";
const ACK: &str = "我知道了";

pub(crate) fn present(snapshot: &UiSnapshot) -> bool {
    snapshot.nodes.iter().any(|n| {
        snapshot.is_visible(n)
            && ((n.role == "label" && n.name == ERROR) || (n.role == "button" && n.name == ACK))
    })
}

pub(crate) fn target(snapshot: &UiSnapshot) -> Option<Target> {
    if status(snapshot).state != LoginState::LoginRequired {
        return None;
    }
    let mut buttons = snapshot
        .nodes
        .iter()
        .filter(|n| n.role == "button" && n.name == ACK && snapshot.is_visible(n));
    let button = buttons.next()?;
    if buttons.next().is_some() || button.name_truncated || !button.state.enabled {
        return None;
    }
    let parent = snapshot.node(button.parent?)?;
    if !matches!(parent.role.as_str(), "filler" | "dialog") || !snapshot.is_visible(parent) {
        return None;
    }
    let mut labels = snapshot
        .nodes
        .iter()
        .filter(|n| n.parent == Some(parent.id) && n.role == "label" && snapshot.is_visible(n));
    let label = labels.next()?;
    if labels.next().is_some() || label.name != ERROR || label.name_truncated {
        return None;
    }
    let frame = snapshot.node(snapshot.frame_of(button)?)?;
    if snapshot.frame_of(label) != Some(frame.id) {
        return None;
    }
    let frame_bounds = frame.bounds?;
    let bounds = button.bounds?;
    if !bounds.has_area() || !frame_bounds.contains(bounds) || !parent.bounds?.contains(bounds) {
        return None;
    }
    Some(Target {
        frame: frame_bounds,
        frame_name: frame.name.clone(),
        bounds,
        name: ACK.into(),
    })
}
