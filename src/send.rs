// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "linux", test))]
pub(crate) mod regions;

use crate::{
    draft,
    error::ReadError,
    model::{Rect, UiNode, UiSnapshot},
    ui::Target,
    wechat::{self, ConversationTarget},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    pub target: ConversationTarget,
    pub text: String,
}

impl SendRequest {
    pub fn validate(&self) -> Result<(), ReadError> {
        if !self.target.is_valid() || !draft::valid_text(&self.text) || self.text.trim().is_empty()
        {
            return Err(ReadError::InvalidSendRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct SendResult {
    pub state: &'static str,
    pub chat: String,
    pub text_chars: usize,
    pub captured_at_unix_ms: u64,
    pub confirmation_source: &'static str,
}

pub(crate) struct Baseline {
    pub pid: u32,
    pub chat: String,
    pub button: Target,
    occurrences: usize,
}

impl Baseline {
    pub fn same_control(&self, other: &Self) -> bool {
        self.pid == other.pid && self.chat == other.chat && self.button == other.button
    }
}

pub(crate) fn plan(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
    text: &str,
) -> Result<Baseline, ReadError> {
    // 已有草稿的拒绝由外层完整写入流程完成；此处必须逐字确认本次准备的内容仍在原会话中。
    let ready =
        draft::verify(snapshot, requested, text).map_err(|_| ReadError::SendControlUnavailable)?;
    let conversation = wechat::current_conversation(snapshot)?;
    let editor = conversation.editor;
    let frame = snapshot
        .frame_of(editor)
        .and_then(|id| snapshot.node(id))
        .ok_or(ReadError::SendControlUnavailable)?;
    let area = editor.bounds.ok_or(ReadError::SendControlUnavailable)?;
    let buttons: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| {
            n.role == "button"
            && ["发送", "Send"].contains(&n.name.as_str())
            && !n.name_truncated && n.state.enabled && snapshot.is_visible(n)
            && snapshot.frame_of(n) == Some(frame.id)
            // 发送按钮在聊天输入区域的下方；消息正文中同名按钮不能成为发送动作目标。
            && n.bounds.is_some_and(|b| b.y >= area.y)
        })
        .collect();
    let button = match buttons.as_slice() {
        [button] => *button,
        _ => return Err(ReadError::SendControlUnavailable),
    };
    let bounds = button.bounds.ok_or(ReadError::SendControlUnavailable)?;
    let mut ancestor = Some(button);
    while let Some(n) = ancestor {
        if n.role != "application"
            && (!n.state.enabled || !n.bounds.is_some_and(|b| contains(b, bounds)))
        {
            return Err(ReadError::SendControlUnavailable);
        }
        ancestor = n.parent.and_then(|id| snapshot.node(id));
    }
    let occurrences = visible_rows(snapshot, conversation.list)
        .iter()
        .filter(|n| matches_text(n, text))
        .count();
    Ok(Baseline {
        pid: snapshot.pid,
        chat: ready.chat,
        button: Target {
            frame: frame.bounds.ok_or(ReadError::SendControlUnavailable)?,
            frame_name: frame.name.clone(),
            bounds,
            name: button.name.clone(),
        },
        occurrences,
    })
}

pub(crate) fn candidate(
    snapshot: &UiSnapshot,
    requested: &ConversationTarget,
    text: &str,
    before: &Baseline,
) -> Result<Target, ReadError> {
    let selected = wechat::navigation::select(snapshot, requested)?;
    let conversation = wechat::current_conversation(snapshot)?;
    let editor = conversation.editor;
    if snapshot.pid != before.pid
        || editor.name != before.chat
        || selected.title != before.chat
        || !editor.interfaces.iter().any(|i| i == "org.a11y.atspi.Text")
        || editor.text_truncated
        || editor.text.as_ref().is_some_and(|s| !s.is_empty())
    {
        return Err(ReadError::SendOutcomeUnknown);
    }
    let rows = visible_rows(snapshot, conversation.list);
    let row = rows.last().ok_or(ReadError::SendOutcomeUnknown)?;
    // 控件 ID 在不同快照中会重排，不能当作消息 ID。要求匹配正文出现在末尾，且可见出现
    // 次数比发送前增加；同样文字已存在、或滚动后无法证明新增时，宁可报告结果未知。
    if !matches_text(row, text)
        || rows.iter().filter(|n| matches_text(n, text)).count() <= before.occurrences
    {
        return Err(ReadError::SendOutcomeUnknown);
    }
    let bounds = row.bounds.ok_or(ReadError::SendOutcomeUnknown)?;
    if !conversation
        .list
        .bounds
        .is_some_and(|clip| contains(clip, bounds))
    {
        return Err(ReadError::SendOutcomeUnknown);
    }
    Ok(Target {
        frame: selected.control.frame,
        frame_name: selected.control.frame_name,
        bounds,
        name: text.into(),
    })
}

pub(crate) fn result(snapshot: &UiSnapshot, before: &Baseline, text: &str) -> SendResult {
    SendResult {
        state: "confirmed_in_ui",
        chat: before.chat.clone(),
        text_chars: text.chars().count(),
        captured_at_unix_ms: snapshot.captured_at_unix_ms,
        confirmation_source: "ui_text_and_pixels",
    }
}

fn visible_rows<'a>(snapshot: &'a UiSnapshot, list: &UiNode) -> Vec<&'a UiNode> {
    snapshot
        .nodes
        .iter()
        .filter(|n| {
            n.parent == Some(list.id)
                && n.role == "list item"
                && snapshot.is_visible(n)
                && n.bounds
                    .zip(list.bounds)
                    .is_some_and(|(b, clip)| b.intersects(clip))
        })
        .collect()
}

fn matches_text(node: &UiNode, text: &str) -> bool {
    if node.name.is_empty() {
        !node.text_truncated && node.text.as_deref() == Some(text)
    } else {
        !node.name_truncated && node.name == text
    }
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.has_area()
        && inner.has_area()
        && inner.x >= outer.x
        && inner.y >= outer.y
        && i64::from(inner.x) + i64::from(inner.width)
            <= i64::from(outer.x) + i64::from(outer.width)
        && i64::from(inner.y) + i64::from(inner.height)
            <= i64::from(outer.y) + i64::from(outer.height)
}

// 当前实测浅色主题的辅助证据。这里只识别普通文字的右侧绿色气泡，不能推广为通用方向
// 解析；深色主题、头像、左侧气泡、状态图标或其他模糊布局都返回 false，不据此确认发送。
#[cfg(any(target_os = "linux", test))]
pub(crate) fn outgoing_pixels(rgb: &[u8], width: usize, height: usize, logical: Rect) -> bool {
    if width < 160 || height < 16 || !logical.has_area() || rgb.len() != width * height * 3 {
        return false;
    }
    let sx = width as f64 / f64::from(logical.width);
    let sy = height as f64 / f64::from(logical.height);
    let scale_x = |n: f64| (n * sx).ceil() as usize;
    let scale_y = |n: f64| (n * sy).ceil() as usize;
    let margin = scale_x(52.0);
    if width <= margin * 2 + 20 {
        return false;
    }
    let pixel = |x: usize, y: usize| &rgb[(y * width + x) * 3..(y * width + x) * 3 + 3];
    let bg = pixel(3, height / 2);
    if *bg.iter().min().unwrap() < 180 || bg.iter().max().unwrap() - bg.iter().min().unwrap() > 16 {
        return false;
    }
    let green = |p: &[u8]| {
        p[0] >= 80
            && p[0] <= 190
            && p[1] >= 180
            && p[2] >= 50
            && p[2] <= 170
            && i16::from(p[1]) - i16::from(p[0]) >= 35
            && i16::from(p[1]) - i16::from(p[2]) >= 45
    };
    let (mut left, mut right, mut top, mut bottom) = (width, 0, height, 0);
    let mut filled_rows = 0;
    for y in 0..height {
        let (mut run, mut longest) = (0, 0);
        for x in margin..width - margin {
            if green(pixel(x, y)) {
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                bottom = bottom.max(y);
                run += 1;
                longest = longest.max(run);
            } else {
                run = 0;
            }
        }
        if longest >= scale_x(12.0) {
            filled_rows += 1;
        }
    }
    if left == width
        || width - right > scale_x(112.0)
        || right - left < scale_x(18.0)
        || bottom - top < scale_y(12.0)
        || filled_rows < scale_y(8.0)
        || left < scale_x(56.0)
    {
        return false;
    }
    // 头像区域已排除；气泡左边的状态区应与聊天背景一致。红色失败图标、灰色发送中
    // 指示或其他非背景内容会使证据不足。颜色只是 UI 证据，不代表服务器送达回执。
    let (a, b) = (left - scale_x(52.0), left - scale_x(4.0));
    let mut busy = 0;
    for y in top..=bottom {
        for x in a..b {
            if pixel(x, y)
                .iter()
                .zip(bg)
                .any(|(c, bg)| c.abs_diff(*bg) > 30)
            {
                busy += 1;
            }
        }
    }
    busy <= (6.0 * sx * sy).ceil() as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::UiState;

    pub(super) fn prepared() -> (UiSnapshot, ConversationTarget, String) {
        let mut s: UiSnapshot =
            serde_json::from_str(include_str!("../tests/fixtures/visible-friend.json")).unwrap();
        let text = "示例发送正文".to_owned();
        let editor = s
            .nodes
            .iter_mut()
            .find(|n| n.role == "text" && n.name == "示例好友")
            .unwrap();
        editor.text = Some(text.clone());
        let frame = s.nodes.iter().find(|n| n.role == "frame").unwrap();
        let frame_id = frame.id;
        let b = frame.bounds.unwrap();
        s.nodes.push(UiNode {
            id: s.nodes.len(),
            parent: Some(frame_id),
            role: "button".into(),
            name: "发送".into(),
            name_truncated: false,
            bounds: Some(Rect {
                x: b.x + b.width - 80,
                y: b.y + b.height - 40,
                width: 60,
                height: 24,
            }),
            state: UiState {
                showing: true,
                visible: true,
                enabled: true,
                ..UiState::default()
            },
            interfaces: vec![],
            text: None,
            text_truncated: false,
        });
        (
            s,
            ConversationTarget::Name {
                name: "示例好友".into(),
            },
            text,
        )
    }

    pub(super) fn empty_editor(s: &mut UiSnapshot) {
        s.nodes
            .iter_mut()
            .find(|n| n.role == "text" && n.name == "示例好友")
            .unwrap()
            .text = None;
    }

    pub(super) fn append_row(s: &mut UiSnapshot, text: &str) {
        let list = s
            .nodes
            .iter()
            .find(|n| n.role == "list" && n.name == "消息")
            .unwrap();
        let parent = list.id;
        let b = list.bounds.unwrap();
        s.nodes.push(UiNode {
            id: s.nodes.len(),
            parent: Some(parent),
            role: "list item".into(),
            name: text.into(),
            name_truncated: false,
            bounds: Some(Rect {
                x: b.x,
                y: b.y + b.height - 40,
                width: b.width,
                height: 35,
            }),
            state: UiState {
                showing: true,
                visible: true,
                enabled: true,
                ..UiState::default()
            },
            interfaces: vec![],
            text: None,
            text_truncated: false,
        });
    }

    #[test]
    fn confirmation_requires_a_new_matching_tail_and_cleared_editor() {
        let (before, target, text) = prepared();
        let baseline = plan(&before, &target, &text).unwrap();
        let mut after = before.clone();
        empty_editor(&mut after);
        assert!(candidate(&after, &target, &text, &baseline).is_err());
        append_row(&mut after, &text);
        assert!(candidate(&after, &target, &text, &baseline).is_ok());
        after
            .nodes
            .iter_mut()
            .find(|n| n.role == "text" && n.name == "示例好友")
            .unwrap()
            .text = Some("仍有草稿".into());
        assert!(candidate(&after, &target, &text, &baseline).is_err());
    }

    #[test]
    fn existing_duplicate_text_does_not_prove_a_new_send() {
        let (mut before, target, text) = prepared();
        append_row(&mut before, &text);
        let baseline = plan(&before, &target, &text).unwrap();
        let mut after = before.clone();
        empty_editor(&mut after);
        assert!(candidate(&after, &target, &text, &baseline).is_err());
        append_row(&mut after, &text);
        assert!(candidate(&after, &target, &text, &baseline).is_ok());
        after.nodes.last_mut().unwrap().name_truncated = true;
        assert!(candidate(&after, &target, &text, &baseline).is_err());
    }

    #[test]
    fn send_button_must_be_enabled_unique_and_below_the_editor() {
        let (mut s, target, text) = prepared();
        assert!(plan(&s, &target, &text).is_ok());
        s.nodes.last_mut().unwrap().state.enabled = false;
        assert!(plan(&s, &target, &text).is_err());
        s.nodes.last_mut().unwrap().state.enabled = true;
        let mut extra = s.nodes.last().unwrap().clone();
        extra.id = s.nodes.len();
        s.nodes.push(extra);
        assert!(plan(&s, &target, &text).is_err());
        s.nodes.pop();
        s.nodes.last_mut().unwrap().bounds.as_mut().unwrap().y = 100;
        assert!(plan(&s, &target, &text).is_err());
    }

    #[test]
    fn visual_evidence_rejects_incoming_avatar_pending_and_failed_states() {
        let logical = Rect {
            x: 0,
            y: 0,
            width: 600,
            height: 60,
        };
        let paint = |rgb: &mut Vec<u8>, x1: usize, x2: usize, y1: usize, y2: usize, c: [u8; 3]| {
            for y in y1..y2 {
                for x in x1..x2 {
                    rgb[(y * 600 + x) * 3..(y * 600 + x) * 3 + 3].copy_from_slice(&c);
                }
            }
        };
        let mut rgb = vec![245; 600 * 60 * 3];
        paint(&mut rgb, 400, 530, 12, 48, [149, 236, 105]);
        assert!(outgoing_pixels(&rgb, 600, 60, logical));
        let baseline = rgb.clone();
        for c in [[245, 60, 60], [160, 160, 160]] {
            let mut rgb = baseline.clone();
            paint(&mut rgb, 365, 378, 24, 37, c);
            assert!(!outgoing_pixels(&rgb, 600, 60, logical));
        }
        let mut rgb = vec![245; 600 * 60 * 3];
        paint(&mut rgb, 60, 170, 12, 48, [149, 236, 105]);
        assert!(!outgoing_pixels(&rgb, 600, 60, logical));
        let mut rgb = vec![245; 600 * 60 * 3];
        paint(&mut rgb, 560, 595, 12, 48, [149, 236, 105]);
        assert!(!outgoing_pixels(&rgb, 600, 60, logical));
        let mut rgb = baseline;
        rgb[(30 * 600 + 3) * 3..(30 * 600 + 3) * 3 + 3].copy_from_slice(&[30, 30, 30]);
        assert!(!outgoing_pixels(&rgb, 600, 60, logical));
    }

    #[test]
    fn send_requires_nonblank_text() {
        assert!(
            SendRequest {
                target: ConversationTarget::FileTransfer {},
                text: " \n\t".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            SendRequest {
                target: ConversationTarget::FileTransfer {},
                text: "中文\n🙂".into()
            }
            .validate()
            .is_ok()
        );
    }
}
