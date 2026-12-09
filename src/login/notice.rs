// SPDX-License-Identifier: MIT
//! Only the exact login notices observed on the Linux client are acknowledged.
use super::{LoginState, status};
use crate::{
    model::{UiNode, UiSnapshot},
    ui::Target,
};

const ERROR: &str = "登录出现错误，请你重新登录。";
const PHONE_LOGOUT: &str = "你已退出微信";
const ACK: &str = "我知道了";
const TITLE: &str = "提示";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notice {
    LoginError,
    PhoneLogout,
}

impl Notice {
    fn from_label(node: &UiNode) -> Option<Self> {
        if node.role != "label" {
            return None;
        }
        match node.name.as_str() {
            ERROR => Some(Self::LoginError),
            PHONE_LOGOUT => Some(Self::PhoneLogout),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NoticeTarget {
    // Revalidation after focus also checks that the same notice is still there.
    notice: Notice,
    pub button: Target,
    /// Qt can expose a modal as an application-level filler, outside the frame.
    /// Its X11 transient window must be matched against this login-frame anchor.
    pub anchor: Option<Target>,
}

pub(crate) fn present(snapshot: &UiSnapshot) -> bool {
    snapshot.nodes.iter().any(|n| {
        snapshot.is_visible(n)
            && (Notice::from_label(n).is_some() || (n.role == "button" && n.name == ACK))
    })
}

pub(crate) fn target(snapshot: &UiSnapshot) -> Option<NoticeTarget> {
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
    if snapshot.frame_of(button).is_none() {
        return detached(snapshot, button);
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
    let notice = Notice::from_label(label)?;
    if labels.next().is_some() || label.name_truncated {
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
    Some(NoticeTarget {
        notice,
        button: Target {
            frame: frame_bounds,
            frame_name: frame.name.clone(),
            bounds,
            name: ACK.into(),
        },
        anchor: None,
    })
}

fn below(snapshot: &UiSnapshot, node: &UiNode, ancestor: usize) -> bool {
    let mut current = Some(node);
    for _ in 0..=snapshot.nodes.len() {
        let Some(node) = current else { return false };
        if node.id == ancestor {
            return true;
        }
        current = node.parent.and_then(|id| snapshot.node(id));
    }
    false
}

fn detached(snapshot: &UiSnapshot, button: &UiNode) -> Option<NoticeTarget> {
    let frame = snapshot
        .nodes
        .iter()
        .find(|n| n.role == "frame" && snapshot.is_visible(n))?;
    let app = snapshot.node(frame.parent?)?;
    if app.role != "application" {
        return None;
    }
    let siblings: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| n.parent == Some(app.id) && n.id != frame.id && snapshot.is_visible(n))
        .collect();
    let [popup] = siblings.as_slice() else {
        return None;
    };
    if popup.role != "filler" || !popup.name.is_empty() || !below(snapshot, button, popup.id) {
        return None;
    }
    let bounds = popup.bounds?;
    if !bounds.contains(button.bounds?) || !frame.bounds?.intersects(bounds) {
        return None;
    }
    let content: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| snapshot.is_visible(n) && below(snapshot, n, popup.id))
        .collect();
    // Match the sampled modal including its title and the button's duplicate
    // label. Unknown controls, extra text, truncated names and other notices stay.
    if content.iter().any(|n| {
        n.name_truncated
            || n.state.editable
            || match n.role.as_str() {
                "filler" => !n.name.is_empty(),
                "button" => n.id != button.id,
                "label" => {
                    (Notice::from_label(n).is_none() && ![TITLE, ACK].contains(&n.name.as_str()))
                        || (n.name == ACK && !below(snapshot, n, button.id))
                }
                _ => true,
            }
    }) {
        return None;
    }
    let mut notices = content
        .iter()
        .filter_map(|n| Notice::from_label(n).map(|notice| (notice, n.bounds)));
    let (notice, label_bounds) = notices.next()?;
    if notices.next().is_some() || !bounds.contains(label_bounds?) {
        return None;
    }
    for text in [TITLE, ACK] {
        let mut labels = content
            .iter()
            .filter(|n| n.role == "label" && n.name == text);
        let label = labels.next()?;
        if labels.next().is_some() || !bounds.contains(label.bounds?) {
            return None;
        }
    }
    Some(NoticeTarget {
        notice,
        button: Target {
            frame: bounds,
            frame_name: frame.name.clone(),
            bounds: button.bounds?,
            name: ACK.into(),
        },
        anchor: Some(Target {
            frame: frame.bounds?,
            frame_name: frame.name.clone(),
            bounds: frame.bounds?,
            name: frame.name.clone(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Rect, UiState};

    fn sample() -> UiSnapshot {
        let frame = Rect {
            x: 473,
            y: 193,
            width: 280,
            height: 380,
        };
        let popup = Rect {
            x: 472,
            y: 296,
            width: 282,
            height: 174,
        };
        let button = Rect {
            x: 557,
            y: 406,
            width: 112,
            height: 30,
        };
        let mut s = UiSnapshot {
            pid: 1,
            captured_at_unix_ms: 0,
            elapsed_ms: 0,
            truncated: false,
            issues: vec![],
            observation: None,
            nodes: vec![],
        };
        // Shape and rectangles sampled from the real detached login-error modal.
        for (parent, role, name, bounds) in [
            (None, "application", "wechat", None),
            (Some(0), "frame", "微信", Some(frame)),
            (Some(1), "button", "登录", Some(frame)),
            (Some(1), "button", "切换账号", Some(frame)),
            (Some(0), "filler", "", Some(popup)),
            (Some(4), "filler", "", Some(popup)),
            (
                Some(5),
                "label",
                "提示",
                Some(Rect {
                    x: 497,
                    y: 328,
                    width: 232,
                    height: 25,
                }),
            ),
            (
                Some(5),
                "label",
                ERROR,
                Some(Rect {
                    x: 497,
                    y: 361,
                    width: 232,
                    height: 21,
                }),
            ),
            (Some(5), "filler", "", Some(button)),
            (Some(8), "filler", "", Some(button)),
            (Some(9), "button", ACK, Some(button)),
            (
                Some(10),
                "label",
                ACK,
                Some(Rect {
                    x: 585,
                    y: 410,
                    width: 56,
                    height: 22,
                }),
            ),
        ] {
            s.nodes.push(UiNode {
                id: s.nodes.len(),
                parent,
                role: role.into(),
                name: name.into(),
                name_truncated: false,
                bounds,
                state: UiState {
                    showing: true,
                    visible: true,
                    enabled: true,
                    ..Default::default()
                },
                interfaces: vec![],
                text: None,
                text_truncated: false,
            });
        }
        s
    }

    #[test]
    fn matches_detached_modal_with_nested_button_and_overhanging_edges() {
        let s = sample();
        assert_eq!(status(&s).state, LoginState::LoginRequired);
        let plan = target(&s).unwrap();
        assert_eq!(plan.anchor.unwrap().frame, s.nodes[1].bounds.unwrap());
        assert_eq!(plan.button.frame, s.nodes[4].bounds.unwrap());
        assert_eq!(plan.button.bounds, s.nodes[10].bounds.unwrap());
        assert!(!s.nodes[1].bounds.unwrap().contains(plan.button.frame));
        assert_eq!(
            super::super::plan(&s, super::super::LoginMethod::Auto).unwrap_err(),
            crate::error::ReadError::PopupBlocked
        );
    }

    #[test]
    fn recognizes_phone_logout_as_a_distinct_notice() {
        let mut s = sample();
        let error = target(&s).unwrap();
        s.nodes[7].name = PHONE_LOGOUT.into();
        assert!(present(&s));
        let logout = target(&s).unwrap();
        assert!(logout.notice == Notice::PhoneLogout);
        assert!(logout != error);
        assert_eq!(
            super::super::plan(&s, super::super::LoginMethod::Auto).unwrap_err(),
            crate::error::ReadError::PopupBlocked
        );

        // Seeing both known messages is still an ambiguous popup.
        let mut duplicate = s.nodes[7].clone();
        duplicate.id = s.nodes.len();
        duplicate.name = ERROR.into();
        s.nodes.push(duplicate);
        assert!(target(&s).is_none());
        s.nodes.pop();

        s.nodes[7].name.push('。');
        assert!(target(&s).is_none());
    }

    #[test]
    fn rejects_other_partial_ambiguous_or_unrelated_modals() {
        for variant in 0..14 {
            let mut s = sample();
            match variant {
                0 => s.nodes[7].name = "其他错误".into(),
                1 => s.nodes[6].name = "其他提示".into(),
                2 => s.nodes[10].state.enabled = false,
                3 => s.nodes[7].name_truncated = true,
                4 => s.truncated = true,
                5 => s.nodes[7].parent = Some(1),
                6 => s.nodes[10].bounds.as_mut().unwrap().x = 9999,
                7 => s.nodes[8].state.showing = false,
                8 => s.nodes[8].parent = Some(9),
                9 => s.nodes[8].role = "text".into(),
                10 => s.nodes[11].parent = Some(5),
                11..=12 => {
                    let mut n = s.nodes[if variant == 11 { 4 } else { 10 }].clone();
                    n.id = s.nodes.len();
                    s.nodes.push(n);
                }
                _ => s.nodes[4].bounds.as_mut().unwrap().width = 10,
            }
            assert!(target(&s).is_none(), "variant {variant}");
        }
    }
}
