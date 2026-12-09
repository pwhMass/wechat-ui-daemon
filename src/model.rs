// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
pub(crate) const MAX_NODES: usize = 1500;
#[cfg(target_os = "linux")]
pub(crate) const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn has_area(self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub(crate) fn contains(self, inner: Self) -> bool {
        self.has_area()
            && inner.has_area()
            && inner.x >= self.x
            && inner.y >= self.y
            && i64::from(inner.x) + i64::from(inner.width)
                <= i64::from(self.x) + i64::from(self.width)
            && i64::from(inner.y) + i64::from(inner.height)
                <= i64::from(self.y) + i64::from(self.height)
    }

    pub fn intersects(self, other: Self) -> bool {
        self.has_area()
            && other.has_area()
            && i64::from(self.x) < i64::from(other.x) + i64::from(other.width)
            && i64::from(other.x) < i64::from(self.x) + i64::from(self.width)
            && i64::from(self.y) < i64::from(other.y) + i64::from(other.height)
            && i64::from(other.y) < i64::from(self.y) + i64::from(self.height)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiState {
    pub showing: bool,
    pub visible: bool,
    pub enabled: bool,
    pub focused: bool,
    pub editable: bool,
    pub defunct: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiNode {
    /// 仅在本次快照内有效，不是可跨请求使用的操作引用。
    pub id: usize,
    pub parent: Option<usize>,
    pub role: String,
    pub name: String,
    pub name_truncated: bool,
    pub bounds: Option<Rect>,
    pub state: UiState,
    pub interfaces: Vec<String>,
    pub text: Option<String>,
    pub text_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureIssue {
    pub node: Option<usize>,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiSnapshot {
    pub pid: u32,
    pub captured_at_unix_ms: u64,
    pub elapsed_ms: u64,
    pub truncated: bool,
    pub issues: Vec<CaptureIssue>,
    pub nodes: Vec<UiNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<UiObservation>,
}

/// checked_cache 只实时检查关键节点，消息内容来自上次正文采集；年龄披露复用边界。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiObservation {
    pub instance_generation: u64,
    pub revision: u64,
    pub mode: String,
    pub structure_captured_at_unix_ms: u64,
    pub structure_age_ms: u64,
    pub structure_max_age_ms: u64,
    pub event_watch_healthy: bool,
    pub geometry_watch_healthy: bool,
}

impl UiSnapshot {
    pub fn node(&self, id: usize) -> Option<&UiNode> {
        self.nodes.get(id).filter(|node| node.id == id)
    }

    pub fn is_visible(&self, node: &UiNode) -> bool {
        let mut current = Some(node);
        // 子控件自身可见还不够：隐藏或失效的祖先会使整个分支不可用。
        // application 是逻辑根，不要求像窗口控件那样具有可见矩形。
        // 有边界的祖先检查也能拒绝无效父节点和循环引用。
        for _ in 0..=self.nodes.len() {
            let Some(item) = current else {
                return true;
            };
            if item.state.defunct {
                return false;
            }
            if item.role != "application"
                && (!item.state.showing
                    || !item.state.visible
                    || !item.bounds.is_some_and(Rect::has_area))
            {
                return false;
            }
            current = match item.parent {
                Some(parent) => match self.node(parent) {
                    Some(parent) => Some(parent),
                    None => return false,
                },
                None => None,
            };
        }
        false
    }

    pub fn frame_of(&self, node: &UiNode) -> Option<usize> {
        let mut current = Some(node);
        for _ in 0..=self.nodes.len() {
            let item = current?;
            if item.role == "frame" {
                return Some(item.id);
            }
            current = item.parent.and_then(|parent| self.node(parent));
        }
        None
    }
}

#[derive(Debug, Serialize)]
pub struct CurrentMessages {
    pub chat: String,
    pub scope: &'static str,
    pub captured_at_unix_ms: u64,
    /// limit 对微信已加载的列表项生效，包含 UI 自身的时间分隔项。
    pub limited: bool,
    pub items: Vec<VisibleChatItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<UiObservation>,
}

#[derive(Debug, Serialize)]
pub struct VisibleChatItem {
    pub kind: &'static str,
    pub text: Option<String>,
    pub text_truncated: bool,
    pub bounds: Option<Rect>,
    pub sender: Option<String>,
    pub direction: Option<String>,
    pub timestamp: Option<String>,
}
