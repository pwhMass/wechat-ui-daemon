// SPDX-License-Identifier: MIT
//! 仅识别已验证的首次新功能说明，不把任意同名微信窗口当作可关闭的提示。
use crate::model::{UiNode, UiSnapshot};
#[cfg(any(target_os = "linux", test))]
use crate::ui::Target;

#[cfg(any(target_os = "linux", test))]
const HEADING: &str = "微信 4.1.13";
#[cfg(any(target_os = "linux", test))]
const FEATURES: &str = "- 支持语音输入文字和发送语音消息；\n- 支持群接龙；\n- 图片视频发送后可合并展示；\n- 朋友圈评论可使用表情和图片；\n- 可滚动截图。";

pub(crate) fn is_wechat_frame(node: &UiNode) -> bool {
    node.role == "frame" && ["微信", "WeChat", "Weixin"].contains(&node.name.as_str())
}

pub(crate) fn has_main_controls(snapshot: &UiSnapshot, frame: usize) -> bool {
    let visible =
        |node: &&UiNode| snapshot.is_visible(node) && snapshot.frame_of(node) == Some(frame);
    snapshot
        .nodes
        .iter()
        .filter(visible)
        .any(|n| n.role == "list" && ["会话", "Chats"].contains(&n.name.as_str()))
        && snapshot.nodes.iter().filter(visible).any(|n| {
            n.role == "text" && n.state.editable && ["搜索", "Search"].contains(&n.name.as_str())
        })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn plan(snapshot: &UiSnapshot) -> Option<Target> {
    if snapshot.truncated || !snapshot.issues.is_empty() {
        return None;
    }
    let mut frames: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| n.role == "frame" && snapshot.is_visible(n))
        .collect();
    if frames.len() != 2
        || frames
            .iter()
            .any(|n| !is_wechat_frame(n) || n.name_truncated)
    {
        return None;
    }
    frames.sort_by_key(|n| {
        n.bounds
            .map_or(0, |r| i64::from(r.width) * i64::from(r.height))
    });
    let popup = frames[0];
    let main = frames[1];
    let bounds = popup.bounds?;
    if !main.bounds?.contains(bounds) || bounds == main.bounds? {
        return None;
    }
    let content: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| snapshot.frame_of(n) == Some(popup.id) && snapshot.is_visible(n))
        .collect();
    if content.iter().filter(|n| n.role == "label").count() != 2
        || content.iter().any(|n| {
            n.state.editable
                || ["list", "dialog"].contains(&n.role.as_str())
                || (n.role == "button" && !n.name.is_empty() && n.name != "关闭")
        })
        || snapshot
            .nodes
            .iter()
            .any(|n| n.role == "dialog" && snapshot.is_visible(n))
    {
        return None;
    }
    // 完整匹配经过实测的标题与说明文字。新版本的文案需单独采样后加入规则。
    let label = |text| {
        content
            .iter()
            .filter(|n| n.role == "label" && !n.name_truncated && n.name == text)
            .count()
            == 1
    };
    if !label(HEADING) || !label(FEATURES) {
        return None;
    }
    let close: Vec<_> = content
        .iter()
        .filter(|n| n.role == "button" && n.name == "关闭" && !n.name_truncated)
        .collect();
    let [button] = close.as_slice() else {
        return None;
    };
    if !button.state.enabled || !bounds.contains(button.bounds?) {
        return None;
    }
    Some(Target {
        frame: bounds,
        frame_name: popup.name.clone(),
        bounds,
        name: HEADING.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Rect, UiState};
    fn fixture() -> UiSnapshot {
        let mut snapshot = UiSnapshot {
            pid: 1,
            captured_at_unix_ms: 0,
            elapsed_ms: 0,
            truncated: false,
            issues: vec![],
            nodes: vec![],
            observation: None,
        };
        for (parent, role, name, bounds) in [
            (None, "application", "wechat", None),
            (
                Some(0),
                "frame",
                "微信",
                Some(Rect {
                    x: 174,
                    y: 64,
                    width: 880,
                    height: 640,
                }),
            ),
            (
                Some(0),
                "frame",
                "微信",
                Some(Rect {
                    x: 333,
                    y: 163,
                    width: 560,
                    height: 440,
                }),
            ),
            (
                Some(2),
                "label",
                HEADING,
                Some(Rect {
                    x: 423,
                    y: 259,
                    width: 460,
                    height: 29,
                }),
            ),
            (
                Some(2),
                "label",
                FEATURES,
                Some(Rect {
                    x: 423,
                    y: 310,
                    width: 460,
                    height: 125,
                }),
            ),
            (
                Some(2),
                "button",
                "关闭",
                Some(Rect {
                    x: 848,
                    y: 164,
                    width: 44,
                    height: 32,
                }),
            ),
            (
                Some(1),
                "list",
                "会话",
                Some(Rect {
                    x: 235,
                    y: 145,
                    width: 240,
                    height: 558,
                }),
            ),
            (
                Some(1),
                "text",
                "搜索",
                Some(Rect {
                    x: 273,
                    y: 110,
                    width: 148,
                    height: 22,
                }),
            ),
        ] {
            snapshot.nodes.push(UiNode {
                id: snapshot.nodes.len(),
                parent,
                role: role.into(),
                name: name.into(),
                name_truncated: false,
                bounds,
                state: UiState {
                    visible: true,
                    showing: true,
                    enabled: true,
                    editable: role == "text",
                    ..UiState::default()
                },
                interfaces: vec![],
                text: None,
                text_truncated: false,
            });
        }
        snapshot
    }
    #[test]
    fn only_the_sampled_intro_is_closeable_and_status_is_read_only() {
        let s = fixture();
        assert_eq!(plan(&s).unwrap().frame, s.nodes[2].bounds.unwrap());
        assert_eq!(
            super::super::status(&s).state,
            super::super::LoginState::BlockedByPopup
        );
        let mut unknown = s.clone();
        unknown.nodes[4].name = "请确认授权".into();
        assert!(plan(&unknown).is_none());
        assert_eq!(
            super::super::status(&unknown).state,
            super::super::LoginState::BlockedByPopup
        );
        unknown.nodes[2].role = "filler".into();
        assert!(plan(&unknown).is_none());
        assert_eq!(
            super::super::status(&unknown).state,
            super::super::LoginState::BlockedByPopup
        );
    }
    #[test]
    fn partial_ambiguous_changed_and_disabled_notices_are_not_closed() {
        for variant in 0..7 {
            let mut s = fixture();
            match variant {
                0 => s.truncated = true,
                1 => s.nodes[3].name_truncated = true,
                2 => s.nodes[3].name = "微信 4.2.0".into(),
                3 => s.nodes[5].state.enabled = false,
                4 => s.nodes[2].bounds.as_mut().unwrap().x = 2000,
                5 => {
                    let mut n = s.nodes[5].clone();
                    n.id = s.nodes.len();
                    s.nodes.push(n);
                }
                _ => s.nodes[4].parent = Some(1),
            }
            assert!(plan(&s).is_none(), "variant {variant}");
        }
    }
}
