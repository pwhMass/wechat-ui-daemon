// SPDX-License-Identifier: MIT

#[cfg(test)]
use crate::model::Rect;
use crate::{
    error::ReadError,
    model::{UiNode, UiSnapshot},
    ui::Target,
};
use serde::{Deserialize, Serialize};

pub(crate) mod intro;
pub(crate) mod notice;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    LoginRequired,
    WaitingForScan,
    WaitingForConfirmation,
    LoggedIn,
    QrExpired,
    BlockedByPopup,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoginStatus {
    pub state: LoginState,
    pub source: &'static str,
    pub captured_at_unix_ms: u64,
    pub can_start: bool,
    pub qr_available: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginMethod {
    #[default]
    Auto,
    Qr,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    #[serde(default)]
    pub method: LoginMethod,
}

#[derive(Debug, Serialize)]
pub struct LoginResult {
    pub action: &'static str,
    pub status: LoginStatus,
}

pub struct QrImage {
    pub png: Vec<u8>,
    pub captured_at_unix_ms: u64,
}

struct Observation<'a> {
    status: LoginStatus,
    frame: Option<&'a UiNode>,
    qr: Option<&'a UiNode>,
    login: Option<&'a UiNode>,
    switch_account: Option<&'a UiNode>,
    refresh: Option<&'a UiNode>,
}

const LOGIN: &[&str] = &["登录", "进入微信", "Log In"];
const SWITCH: &[&str] = &["切换账号", "Switch Account"];
const SCAN: &[&str] = &[
    "Scan to log in",
    "Scan QR code to log in",
    "扫描二维码登录",
    "扫码登录",
];
const CONFIRM: &[&str] = &[
    "需在手机上完成登录",
    "Confirm login on your phone",
    "Confirm on Phone",
    "Confirm Login on Phone",
    "Please confirm on your phone",
    "请在手机上确认登录",
    "请在手机上点击登录",
];
const EXPIRED: &[&str] = &[
    "QR code expired",
    "QR Code Expired",
    "QR code has expired",
    "二维码已失效",
    "二维码已过期",
];
const REFRESH: &[&str] = &[
    "Refresh",
    "Refresh QR Code",
    "Refresh QR code",
    "刷新",
    "刷新二维码",
];

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unique<'a>(nodes: impl Iterator<Item = &'a UiNode>) -> Option<&'a UiNode> {
    let mut nodes = nodes;
    let first = nodes.next()?;
    nodes.next().is_none().then_some(first)
}

fn observe(snapshot: &UiSnapshot) -> Observation<'_> {
    // 从 Unknown 开始，仅在完整快照中确认受支持的控件组合后才改变状态。
    // 登录状态来自当前 UI，不代表网络在线或手机“已登录设备”页的实时状态。
    let mut result = Observation {
        status: LoginStatus {
            state: LoginState::Unknown,
            source: "ui",
            captured_at_unix_ms: snapshot.captured_at_unix_ms,
            can_start: false,
            qr_available: false,
        },
        frame: None,
        qr: None,
        login: None,
        switch_account: None,
        refresh: None,
    };
    if snapshot.truncated || !snapshot.issues.is_empty() {
        return result;
    }
    // 多个可见 frame 可能是独立聊天或弹窗，当前不猜哪个窗口可操作。
    let frame = unique(
        snapshot
            .nodes
            .iter()
            .filter(|n| n.role == "frame" && snapshot.is_visible(n) && !n.name_truncated),
    );
    let Some(frame) = frame else {
        if snapshot.nodes.iter().any(|n| {
            intro::is_wechat_frame(n)
                && snapshot.is_visible(n)
                && intro::has_main_controls(snapshot, n.id)
        }) {
            result.status.state = LoginState::BlockedByPopup;
        }
        return result;
    };
    if !["Weixin", "WeChat", "微信"].contains(&frame.name.as_str()) {
        return result;
    }
    let visible: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| {
            snapshot.is_visible(n) && !n.name_truncated && snapshot.frame_of(n) == Some(frame.id)
        })
        .collect();
    let button = |names: &[&str]| {
        unique(
            visible
                .iter()
                .copied()
                .filter(|n| n.role == "button" && names.contains(&normalized(&n.name).as_str())),
        )
    };
    let label = |names: &[&str]| {
        visible
            .iter()
            .any(|n| n.role == "label" && names.contains(&normalized(&n.name).as_str()))
    };
    result.frame = Some(frame);
    result.login = button(LOGIN);
    result.switch_account = button(SWITCH);
    result.refresh = button(REFRESH);
    result.qr = unique(visible.iter().copied().filter(|n| {
        ["image", "icon", "label", "button"].contains(&n.role.as_str())
            && ["QR Code", "二维码"].contains(&n.name.as_str())
    }));
    let scan = label(SCAN);
    let confirm = label(CONFIRM);
    let expired = label(EXPIRED);
    let login_page = result.login.is_some() && result.switch_account.is_some();
    let main = intro::has_main_controls(snapshot, frame.id);
    // Qt 的自定义菜单也可能以 application 下的 filler 暴露，而不是 frame/dialog。
    if main
        && snapshot.nodes.iter().any(|n| {
            n.id != frame.id
                && n.parent == frame.parent
                && n.bounds.is_some_and(crate::model::Rect::has_area)
                && snapshot.is_visible(n)
        })
    {
        result.status.state = LoginState::BlockedByPopup;
        return result;
    }
    // 同时出现主界面和登录标记，可能是页面切换中的混合快照，应继续报告 Unknown。
    if main && (scan || confirm || expired || login_page) {
        return result;
    }
    result.status.state = if main {
        LoginState::LoggedIn
    } else if confirm && !scan && !expired && !login_page {
        LoginState::WaitingForConfirmation
    } else if expired
        && (result.qr.is_some() || scan || result.refresh.is_some())
        && !confirm
        && !login_page
    {
        LoginState::QrExpired
    } else if scan && result.qr.is_some() && !confirm && !expired && !login_page {
        LoginState::WaitingForScan
    } else if login_page && !scan && !confirm && !expired {
        LoginState::LoginRequired
    } else {
        LoginState::Unknown
    };
    result.status.qr_available = result.status.state == LoginState::WaitingForScan;
    result.status.can_start = match result.status.state {
        LoginState::LoginRequired => result.login.is_some_and(|n| n.state.enabled),
        LoginState::QrExpired => result.refresh.is_some_and(|n| n.state.enabled),
        _ => false,
    };
    result
}

pub fn status(snapshot: &UiSnapshot) -> LoginStatus {
    observe(snapshot).status
}

fn target(frame: &UiNode, node: &UiNode) -> Result<Target, ReadError> {
    if !node.state.enabled {
        return Err(ReadError::WindowChanged);
    }
    Ok(Target {
        frame: frame.bounds.ok_or(ReadError::WindowChanged)?,
        frame_name: frame.name.clone(),
        bounds: node.bounds.ok_or(ReadError::WindowChanged)?,
        name: node.name.clone(),
    })
}

pub(crate) fn qr_target(snapshot: &UiSnapshot) -> Result<Target, ReadError> {
    let observation = observe(snapshot);
    if !observation.status.qr_available {
        return Err(ReadError::QrUnavailable);
    }
    target(
        observation.frame.ok_or(ReadError::QrUnavailable)?,
        observation.qr.ok_or(ReadError::QrUnavailable)?,
    )
}

pub(crate) fn plan(
    snapshot: &UiSnapshot,
    method: LoginMethod,
) -> Result<Option<(&'static str, Target)>, ReadError> {
    let observation = observe(snapshot);
    if observation.status.state == LoginState::LoginRequired && notice::present(snapshot) {
        return Err(ReadError::PopupBlocked);
    }
    let (action, node) = match observation.status.state {
        LoginState::LoggedIn | LoginState::WaitingForConfirmation | LoginState::WaitingForScan => {
            // 这些状态无需再点击；尤其不能为了 qr 请求而退出已登录账号。
            return Ok(None);
        }
        LoginState::LoginRequired => match method {
            LoginMethod::Auto => ("clicked_login", observation.login),
            LoginMethod::Qr => ("shown_qr", observation.switch_account),
        },
        LoginState::QrExpired => ("refreshed_qr", observation.refresh),
        LoginState::Unknown => return Err(ReadError::LoginUnknown),
        LoginState::BlockedByPopup => return Err(ReadError::PopupBlocked),
    };
    Ok(Some((
        action,
        target(
            observation.frame.ok_or(ReadError::LoginUnknown)?,
            node.ok_or(ReadError::LoginUnknown)?,
        )?,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CaptureIssue, UiState};
    fn base() -> UiSnapshot {
        let mut snapshot = UiSnapshot {
            pid: 7,
            captured_at_unix_ms: 42,
            elapsed_ms: 1,
            truncated: false,
            issues: vec![],
            nodes: vec![],
            observation: None,
        };
        add(&mut snapshot, None, "application", "wechat");
        add(&mut snapshot, Some(0), "frame", "微信");
        snapshot
    }
    fn add(snapshot: &mut UiSnapshot, parent: Option<usize>, role: &str, name: &str) -> usize {
        let id = snapshot.nodes.len();
        snapshot.nodes.push(UiNode {
            id,
            parent,
            role: role.into(),
            name: name.into(),
            name_truncated: false,
            bounds: Some(Rect {
                x: 100,
                y: 100,
                width: 280,
                height: 380,
            }),
            state: UiState {
                showing: true,
                visible: true,
                enabled: true,
                editable: role == "text",
                ..UiState::default()
            },
            interfaces: vec![],
            text: None,
            text_truncated: false,
        });
        id
    }
    fn remembered() -> UiSnapshot {
        let mut s = base();
        add(&mut s, Some(1), "button", "登录");
        add(&mut s, Some(2), "label", "登录");
        add(&mut s, Some(1), "button", "切换账号");
        s
    }
    fn qr() -> UiSnapshot {
        let mut s = base();
        add(&mut s, Some(1), "label", "扫码登录");
        add(&mut s, Some(1), "button", "二维码");
        s
    }
    #[test]
    fn only_the_exact_login_error_notice_is_acknowledged() {
        let mut s = remembered();
        let panel = add(&mut s, Some(1), "filler", "");
        let label = add(&mut s, Some(panel), "label", "登录出现错误，请你重新登录。");
        let button = add(&mut s, Some(panel), "button", "我知道了");
        assert_eq!(status(&s).state, LoginState::LoginRequired);
        assert_eq!(notice::target(&s).unwrap().button.name, "我知道了");
        assert_eq!(
            plan(&s, LoginMethod::Auto).unwrap_err(),
            ReadError::PopupBlocked
        );
        for mode in 0..7 {
            let mut bad = s.clone();
            match mode {
                0 => bad.nodes[label].name = "其他错误".into(),
                1 => {
                    add(&mut bad, Some(panel), "button", "我知道了");
                }
                2 => bad.nodes[button].state.enabled = false,
                3 => bad.nodes[label].name_truncated = true,
                4 => bad.truncated = true,
                5 => bad.nodes[label].parent = Some(1),
                _ => bad.nodes[button].bounds.as_mut().unwrap().x = 9999,
            }
            assert!(notice::target(&bad).is_none(), "mode {mode}");
        }
        // The same words inside a chat are never a login command.
        add(&mut s, Some(1), "list", "会话");
        add(&mut s, Some(1), "text", "搜索");
        assert!(notice::target(&s).is_none());
    }

    #[test]
    fn login_methods_choose_only_the_unique_supported_login_button() {
        let mut s = remembered();
        assert_eq!(status(&s).state, LoginState::LoginRequired);
        assert_eq!(
            plan(&s, LoginMethod::Auto).unwrap().unwrap().0,
            "clicked_login"
        );
        assert_eq!(plan(&s, LoginMethod::Qr).unwrap().unwrap().0, "shown_qr");
        s.nodes[2].state.enabled = false;
        assert!(!status(&s).can_start);
        assert_eq!(
            plan(&s, LoginMethod::Auto).unwrap_err(),
            ReadError::WindowChanged
        );
        add(&mut s, Some(1), "button", "登录");
        assert_eq!(status(&s).state, LoginState::Unknown);
        assert_eq!(
            plan(&s, LoginMethod::Auto).unwrap_err(),
            ReadError::LoginUnknown
        );
    }
    #[test]
    fn qr_requires_login_instruction_and_unique_visible_image() {
        let mut s = qr();
        assert_eq!(status(&s).state, LoginState::WaitingForScan);
        assert!(status(&s).qr_available);
        assert!(qr_target(&s).is_ok());
        assert!(plan(&s, LoginMethod::Qr).unwrap().is_none());
        add(&mut s, Some(1), "icon", "二维码");
        assert_eq!(status(&s).state, LoginState::Unknown);
        assert_eq!(qr_target(&s).unwrap_err(), ReadError::QrUnavailable);
    }
    #[test]
    fn phone_confirmation_and_logged_in_states_do_not_click_or_export_chat_images() {
        let mut confirm = base();
        add(&mut confirm, Some(1), "label", "需在手机上完成登录");
        assert_eq!(status(&confirm).state, LoginState::WaitingForConfirmation);
        assert!(plan(&confirm, LoginMethod::Auto).unwrap().is_none());
        let mut main = base();
        add(&mut main, Some(1), "list", "会话");
        add(&mut main, Some(1), "text", "搜索");
        add(&mut main, Some(1), "icon", "二维码");
        assert_eq!(status(&main).state, LoginState::LoggedIn);
        assert_eq!(qr_target(&main).unwrap_err(), ReadError::QrUnavailable);
        assert!(plan(&main, LoginMethod::Qr).unwrap().is_none());
        add(&mut main, Some(1), "label", "扫码登录");
        assert_eq!(status(&main).state, LoginState::Unknown);
    }
    #[test]
    fn expired_codes_are_not_exported_and_refresh_requires_an_enabled_control() {
        let mut s = qr();
        add(&mut s, Some(1), "label", "二维码已过期");
        let button = add(&mut s, Some(1), "button", "刷新二维码");
        assert_eq!(status(&s).state, LoginState::QrExpired);
        assert_eq!(qr_target(&s).unwrap_err(), ReadError::QrUnavailable);
        assert_eq!(
            plan(&s, LoginMethod::Auto).unwrap().unwrap().0,
            "refreshed_qr"
        );
        s.nodes[button].state.enabled = false;
        assert!(plan(&s, LoginMethod::Auto).is_err());
    }
    #[test]
    fn partial_hidden_and_multiple_window_snapshots_fail_closed() {
        for mut s in [remembered(), qr()] {
            s.truncated = true;
            assert_eq!(status(&s).state, LoginState::Unknown);
            s.truncated = false;
            s.issues.push(CaptureIssue {
                node: None,
                code: "test".into(),
            });
            assert_eq!(status(&s).state, LoginState::Unknown);
            s.issues.clear();
            s.nodes[1].state.showing = false;
            assert_eq!(status(&s).state, LoginState::Unknown);
            s.nodes[1].state.showing = true;
            add(&mut s, Some(0), "frame", "微信");
            assert_eq!(status(&s).state, LoginState::Unknown);
            assert!(plan(&s, LoginMethod::Qr).is_err());
        }
    }
    #[test]
    fn english_ui_names_remain_supported_as_supplementary_regression() {
        let mut confirm = base();
        add(&mut confirm, Some(1), "label", "需在手机上完成登录");
        let mut main = base();
        add(&mut main, Some(1), "list", "会话");
        add(&mut main, Some(1), "text", "搜索");
        for (mut s, expected) in [
            (remembered(), LoginState::LoginRequired),
            (qr(), LoginState::WaitingForScan),
            (confirm, LoginState::WaitingForConfirmation),
            (main, LoginState::LoggedIn),
        ] {
            for n in &mut s.nodes {
                n.name = match n.name.as_str() {
                    "微信" => "Weixin".into(),
                    "登录" => "Log In".into(),
                    "切换账号" => "Switch Account".into(),
                    "扫码登录" => "Scan to log in".into(),
                    "二维码" => "QR Code".into(),
                    "需在手机上完成登录" => "Confirm on Phone".into(),
                    "会话" => "Chats".into(),
                    "搜索" => "Search".into(),
                    _ => n.name.clone(),
                };
            }
            assert_eq!(status(&s).state, expected);
            assert!(plan(&s, LoginMethod::Auto).is_ok());
        }
    }
}
