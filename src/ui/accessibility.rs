// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    fs,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use atspi::{
    CoordType, Interface, ObjectRefOwned, State,
    proxy::{accessible::AccessibleProxy, component::ComponentProxy, text::TextProxy},
    zbus::{self, Connection, fdo::DBusProxy, proxy::CacheProperties},
};

use super::UiConfig;
use crate::{
    error::ReadError,
    model::{CaptureIssue, Rect, UiNode, UiSnapshot, UiState},
};

const MAX_NODES: usize = 1500;
const MAX_DEPTH: usize = 32;
const MAX_TEXT_CHARS: usize = 4096;
const ROOT: &str = "/org/a11y/atspi/accessible/root";

fn process_matches(pid: u32, uid: u32) -> bool {
    let path = format!("/proc/{pid}");
    fs::metadata(&path).is_ok_and(|metadata| metadata.uid() == uid)
        && fs::read_to_string(format!("{path}/comm")).is_ok_and(|name| name.trim() == "wechat")
}

pub(super) fn find_process(config: &UiConfig) -> Result<u32, ReadError> {
    let uid = fs::metadata("/proc/self")
        .map_err(|_| ReadError::ProcessNotFound)?
        .uid();
    if let Some(pid) = config.pid {
        if config
            .process_start_time
            .is_some_and(|expected| super::process_start_time(pid).ok() != Some(expected))
        {
            return Err(ReadError::ProcessNotFound);
        }
        return process_matches(pid, uid)
            .then_some(pid)
            .ok_or(ReadError::ProcessNotFound);
    }
    let matches: Vec<_> = fs::read_dir("/proc")
        .map_err(|_| ReadError::ProcessNotFound)?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| process_matches(*pid, uid))
        .collect();
    match matches.as_slice() {
        [] => Err(ReadError::ProcessNotFound),
        [pid] => Ok(*pid),
        _ => Err(ReadError::AmbiguousProcesses),
    }
}

fn session_address(config: &UiConfig, pid: u32) -> Result<String, ReadError> {
    if let Some(address) = &config.session_bus_address {
        return Ok(address.clone());
    }
    // 已有微信可能不在 daemon 当前 D-Bus 会话中，因此从目标进程获取其实际会话地址。
    let bytes =
        fs::read(format!("/proc/{pid}/environ")).map_err(|_| ReadError::SessionUnavailable)?;
    bytes
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"DBUS_SESSION_BUS_ADDRESS="))
        .filter(|address| !address.is_empty())
        .and_then(|address| String::from_utf8(address.to_vec()).ok())
        .ok_or(ReadError::SessionUnavailable)
}

async fn connect(address: &str) -> Result<Connection, zbus::Error> {
    zbus::connection::Builder::address(address)?
        .method_timeout(Duration::from_secs(1))
        .build()
        .await
}

fn capped(text: String) -> (String, bool) {
    if text.chars().count() > MAX_TEXT_CHARS {
        (text.chars().take(MAX_TEXT_CHARS).collect(), true)
    } else {
        (text, false)
    }
}

async fn read_node(
    bus: &Connection,
    object: &ObjectRefOwned,
    id: usize,
    parent: Option<usize>,
) -> Result<Option<(UiNode, Vec<ObjectRefOwned>)>, zbus::Error> {
    let Some(destination) = object.name() else {
        return Ok(None);
    };
    let proxy = AccessibleProxy::builder(bus)
        .destination(destination.as_str())?
        .path(object.path().as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let role = proxy.get_role().await?.to_string();
    let states = proxy.get_state().await?;
    let state = UiState {
        showing: states.contains(State::Showing),
        visible: states.contains(State::Visible),
        enabled: states.contains(State::Enabled),
        focused: states.contains(State::Focused),
        editable: states.contains(State::Editable),
        defunct: states.contains(State::Defunct),
    };
    // None 表示正常跳过隐藏分支，Err 才是读取失败；失败会写入 issues，防止误报完整快照。
    // application 是逻辑根，即使它本身没有普通控件的可见状态，也需要继续遍历。
    if state.defunct || (role != "application" && (!state.showing || !state.visible)) {
        return Ok(None);
    }
    let interfaces = proxy.get_interfaces().await?;
    let bounds = if interfaces.contains(Interface::Component) {
        let component = ComponentProxy::builder(bus)
            .destination(destination.as_str())?
            .path(object.path().as_str())?
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let (x, y, width, height) = component.get_extents(CoordType::Screen).await?;
        let bounds = Rect {
            x,
            y,
            width,
            height,
        };
        if role != "application" && !bounds.has_area() {
            return Ok(None);
        }
        Some(bounds)
    } else {
        None
    };
    let (name, name_truncated) = capped(proxy.name().await?);
    let (text, text_truncated) = if interfaces.contains(Interface::Text) {
        let text = TextProxy::builder(bus)
            .destination(destination.as_str())?
            .path(object.path().as_str())?
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let count = text.character_count().await?.max(0) as usize;
        let body = if count > 0 {
            Some(text.get_text(0, count.min(MAX_TEXT_CHARS) as i32).await?)
        } else {
            None
        };
        (body, count > MAX_TEXT_CHARS)
    } else {
        (None, false)
    };
    let children = proxy.get_children().await?;
    Ok(Some((
        UiNode {
            id,
            parent,
            role,
            name,
            name_truncated,
            bounds,
            state,
            interfaces: interfaces
                .iter()
                .map(|interface| format!("org.a11y.atspi.{interface:?}"))
                .collect(),
            text,
            text_truncated,
        },
        children,
    )))
}

pub(super) async fn capture(config: &UiConfig) -> Result<UiSnapshot, ReadError> {
    let started = Instant::now();
    let captured_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let pid = find_process(config)?;
    let address = session_address(config, pid)?;
    let session = connect(&address)
        .await
        .map_err(|_| ReadError::SessionUnavailable)?;
    // 会话总线只用于询问 org.a11y.Bus；真正的控件树位于它返回的独立无障碍总线上。
    let a11y = zbus::Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .await
        .map_err(|_| ReadError::AccessibilityUnavailable)?;
    let address: String = a11y
        .call("GetAddress", &())
        .await
        .map_err(|_| ReadError::AccessibilityUnavailable)?;
    let bus = connect(&address)
        .await
        .map_err(|_| ReadError::AccessibilityUnavailable)?;
    let registry = AccessibleProxy::builder(&bus)
        .destination("org.a11y.atspi.Registry")
        .map_err(|_| ReadError::AccessibilityUnavailable)?
        .path(ROOT)
        .map_err(|_| ReadError::AccessibilityUnavailable)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|_| ReadError::AccessibilityUnavailable)?;
    let dbus = DBusProxy::new(&bus)
        .await
        .map_err(|_| ReadError::AccessibilityUnavailable)?;
    let applications = registry
        .get_children()
        .await
        .map_err(|_| ReadError::AccessibilityUnavailable)?;
    // 应用名不能确定进程身份；向总线查询连接所属 PID，只遍历绑定微信注册的根。
    let mut roots = Vec::new();
    for application in applications {
        if let Some(name) = application.name()
            && dbus
                .get_connection_unix_process_id(name.clone().into())
                .await
                .ok()
                == Some(pid)
        {
            roots.push(application);
        }
    }
    if roots.len() != 1 {
        return Err(ReadError::WechatNotAccessible);
    }

    let mut snapshot = UiSnapshot {
        pid,
        captured_at_unix_ms,
        elapsed_ms: 0,
        truncated: false,
        issues: Vec::new(),
        nodes: Vec::new(),
    };
    let mut stack = vec![(roots.remove(0), None, 0_usize)];
    let mut seen = HashSet::new();
    while let Some((object, parent, depth)) = stack.pop() {
        if object.is_null() {
            continue;
        }
        // 对象路径只在所属 D-Bus 连接内唯一，因此必须连同连接名一起判重。
        let key = (
            object.name_as_str().map(str::to_owned),
            object.path_as_str().to_owned(),
        );
        if !seen.insert(key) {
            continue;
        }
        if snapshot.nodes.len() >= MAX_NODES {
            snapshot.truncated = true;
            snapshot.issues.push(CaptureIssue {
                node: parent,
                code: "node_limit".into(),
            });
            break;
        }
        if depth > MAX_DEPTH {
            snapshot.truncated = true;
            snapshot.issues.push(CaptureIssue {
                node: parent,
                code: "depth_limit".into(),
            });
            continue;
        }
        match read_node(&bus, &object, snapshot.nodes.len(), parent).await {
            Ok(Some((node, children))) => {
                let id = node.id;
                snapshot.nodes.push(node);
                stack.extend(
                    children
                        .into_iter()
                        // 栈是后进先出，逆序压入才能保留控件原来的先后顺序。
                        .rev()
                        .map(|child| (child, Some(id), depth + 1)),
                );
            }
            Ok(None) => {}
            Err(_) => snapshot.issues.push(CaptureIssue {
                node: parent,
                code: "node_read_failed".into(),
            }),
        }
    }
    snapshot.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(snapshot)
}
