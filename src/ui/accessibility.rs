// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    fs,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use atspi::{
    CoordType, Interface, ObjectRefOwned, State,
    proxy::{
        accessible::AccessibleProxy, component::ComponentProxy, editable_text::EditableTextProxy,
        text::TextProxy,
    },
    zbus::{self, Connection, fdo::DBusProxy, proxy::CacheProperties},
};

mod session;
pub(super) use session::{DraftAccess, SendAccess, SendEditor, Session};

use super::UiConfig;
use crate::{
    draft::{self, Editor},
    error::ReadError,
    model::{CaptureIssue, MAX_DEPTH, MAX_NODES, Rect, UiNode, UiSnapshot, UiState},
    telemetry::{self, Stage},
    wechat::ConversationTarget,
};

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
    let Some((node, proxy)) = read_node_properties(bus, object, id, parent, true).await? else {
        return Ok(None);
    };
    let children = telemetry::node_call(proxy.get_children()).await?;
    Ok(Some((node, children)))
}

async fn read_node_properties<'a>(
    bus: &'a Connection,
    object: &'a ObjectRefOwned,
    id: usize,
    parent: Option<usize>,
    read_body: bool,
) -> Result<Option<(UiNode, AccessibleProxy<'a>)>, zbus::Error> {
    let Some(destination) = object.name() else {
        return Ok(None);
    };
    let proxy = AccessibleProxy::builder(bus)
        .destination(destination.as_str())?
        .path(object.path().as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let role = telemetry::node_call(proxy.get_role()).await?.to_string();
    let states = telemetry::node_call(proxy.get_state()).await?;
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
    let interfaces = telemetry::node_call(proxy.get_interfaces()).await?;
    let bounds = if interfaces.contains(Interface::Component) {
        let component = ComponentProxy::builder(bus)
            .destination(destination.as_str())?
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
        if role != "application" && !bounds.has_area() {
            return Ok(None);
        }
        Some(bounds)
    } else {
        None
    };
    let (name, name_truncated) = capped(telemetry::node_call(proxy.name()).await?);
    let (text, text_truncated) = if read_body && interfaces.contains(Interface::Text) {
        read_text(bus, object).await?
    } else {
        (None, false)
    };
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
        proxy,
    )))
}

async fn read_text(
    bus: &Connection,
    object: &ObjectRefOwned,
) -> Result<(Option<String>, bool), zbus::Error> {
    let text = text_proxy(bus, object).await?;
    let count = telemetry::node_call(text.character_count()).await?.max(0) as usize;
    let body = if count > 0 {
        Some(telemetry::node_call(text.get_text(0, count.min(MAX_TEXT_CHARS) as i32)).await?)
    } else {
        None
    };
    Ok((body, count > MAX_TEXT_CHARS))
}

async fn text_proxy<'a>(
    bus: &'a Connection,
    object: &'a ObjectRefOwned,
) -> Result<TextProxy<'a>, zbus::Error> {
    TextProxy::builder(bus)
        .destination(
            object
                .name()
                .ok_or(zbus::Error::Failure("missing owner".into()))?
                .as_str(),
        )?
        .path(object.path().as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn read_children(
    bus: &Connection,
    object: &ObjectRefOwned,
) -> Result<Vec<ObjectRefOwned>, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    telemetry::node_call(proxy.get_children()).await
}

async fn read_name(bus: &Connection, object: &ObjectRefOwned) -> Result<String, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    telemetry::node_call(proxy.name()).await
}

async fn accessible_proxy<'a>(
    bus: &'a Connection,
    object: &'a ObjectRefOwned,
) -> Result<AccessibleProxy<'a>, zbus::Error> {
    let destination = object
        .name()
        .ok_or(zbus::Error::Failure("missing owner".into()))?;
    AccessibleProxy::builder(bus)
        .destination(destination.as_str())?
        .path(object.path().as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn read_visible_geometry(
    bus: &Connection,
    object: &ObjectRefOwned,
    proxy: &AccessibleProxy<'_>,
) -> Result<Option<(UiState, Rect)>, zbus::Error> {
    let states = telemetry::node_call(proxy.get_state()).await?;
    let state = UiState {
        showing: states.contains(State::Showing),
        visible: states.contains(State::Visible),
        enabled: states.contains(State::Enabled),
        focused: states.contains(State::Focused),
        editable: states.contains(State::Editable),
        defunct: states.contains(State::Defunct),
    };
    if state.defunct || !state.showing || !state.visible {
        return Ok(None);
    }
    let component = ComponentProxy::builder(bus)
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
    let (x, y, width, height) =
        telemetry::node_call(component.get_extents(CoordType::Screen)).await?;
    let bounds = Rect {
        x,
        y,
        width,
        height,
    };
    if !bounds.has_area() {
        return Ok(None);
    }
    Ok(Some((state, bounds)))
}

/// 发送按钮的直接父容器只用于核对可见性和裁切矩形。
async fn read_container(
    bus: &Connection,
    object: &ObjectRefOwned,
    old: &UiNode,
) -> Result<Option<UiNode>, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    let Some((state, bounds)) = read_visible_geometry(bus, object, &proxy).await? else {
        return Ok(None);
    };
    let mut node = old.clone();
    node.state = state;
    node.bounds = Some(bounds);
    Ok(Some(node))
}

// 连接和对象引用保留在实例内部，绝不把 D-Bus 引用作为 HTTP 控件 ID 暴露。
#[derive(Clone)]
struct Captured {
    snapshot: UiSnapshot,
    bus: Connection,
    objects: Vec<ObjectRefOwned>,
    children: Vec<Vec<ObjectRefOwned>>,
}

async fn connect_root(config: &UiConfig) -> Result<(Connection, ObjectRefOwned, u32), ReadError> {
    let pid = telemetry::measure_sync("find_process", || find_process(config))?;
    let address = session_address(config, pid)?;
    let session = telemetry::measure("session_connect", async {
        connect(&address)
            .await
            .map_err(|_| ReadError::SessionUnavailable)
    })
    .await?;
    let mut discovery = Stage::new("a11y_discovery_connect");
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
    discovery.ok();
    drop(discovery);
    let mut registry_stage = Stage::new("registry_lookup");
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

    registry_stage.ok();
    drop(registry_stage);

    Ok((bus, roots.remove(0), pid))
}

async fn capture_on(
    bus: &Connection,
    root: &ObjectRefOwned,
    pid: u32,
) -> Result<Captured, ReadError> {
    telemetry::measure("capture_bound", async {
        let started = Instant::now();
        let captured_at_unix_ms = now_ms();
        let mut walk = Stage::new("walk_nodes");
        let mut snapshot = UiSnapshot {
            pid,
            captured_at_unix_ms,
            elapsed_ms: 0,
            truncated: false,
            issues: Vec::new(),
            nodes: Vec::new(),
            observation: None,
        };
        let mut stack = vec![(root.clone(), None, 0_usize)];
        let mut seen = HashSet::new();
        let mut objects = Vec::new();
        let mut links = Vec::new();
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
            match read_node(bus, &object, snapshot.nodes.len(), parent).await {
                Ok(Some((node, children))) => {
                    let id = node.id;
                    snapshot.nodes.push(node);
                    objects.push(object);
                    links.push(children.clone());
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
        walk.ok();
        drop(walk);
        telemetry::capture_stats(
            snapshot.nodes.len(),
            snapshot.issues.len(),
            snapshot.truncated,
        );
        snapshot.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(Captured {
            snapshot,
            bus: bus.clone(),
            objects,
            children: links,
        })
    })
    .await
}

async fn set_draft(
    captured: Captured,
    config: &UiConfig,
    requested: &ConversationTarget,
    expected: &Editor,
    text: &str,
) -> Result<(), ReadError> {
    // node_id 只用于定位 captured 内的引用，写入前仍直接读取该对象，不能相信旧正文。
    let current = draft::prepare(&captured.snapshot, requested)?;
    if !expected.same_target(&current) {
        return Err(ReadError::DraftEditorUnavailable);
    }
    let object = captured
        .objects
        .get(current.node_id)
        .ok_or(ReadError::DraftEditorUnavailable)?;
    let parent = captured
        .snapshot
        .node(current.node_id)
        .and_then(|n| n.parent);
    // 在写入前最后核对目标对象的名称、位置、状态和内容。检查与写入不是客户端原子操作，
    // 串行 worker 只排除本服务请求之间的干扰，不能锁住其他程序或人工操作。
    let (live, _) = tokio::time::timeout(
        Duration::from_secs(5),
        read_node(&captured.bus, object, current.node_id, parent),
    )
    .await
    .map_err(|_| ReadError::CaptureTimedOut)?
    .map_err(|_| ReadError::DraftEditorUnavailable)?
    .ok_or(ReadError::DraftEditorUnavailable)?;
    if live.role != "text"
        || live.name != expected.control.name
        || live.bounds != Some(expected.control.bounds)
        || !live.state.enabled
        || !live.state.editable
        || !["org.a11y.atspi.Text", "org.a11y.atspi.EditableText"]
            .iter()
            .all(|i| live.interfaces.iter().any(|s| s == i))
    {
        return Err(ReadError::DraftEditorUnavailable);
    }
    if live.text_truncated || live.text.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err(ReadError::DraftNotEmpty);
    }
    write_empty_editor(&captured.bus, object, config, expected.pid, text).await
}

/// 调用方已实时确认目标、接口、可编辑状态及空正文。这里紧接着做最终字符数检查并设置，
/// 不再完整读取一次同一编辑框；仍只允许一次设置，失败或超时不重试。
async fn write_empty_editor(
    bus: &Connection,
    object: &ObjectRefOwned,
    config: &UiConfig,
    expected_pid: u32,
    text: &str,
) -> Result<(), ReadError> {
    if find_process(config)? != expected_pid {
        return Err(ReadError::DraftEditorUnavailable);
    }
    let destination = object.name().ok_or(ReadError::DraftEditorUnavailable)?;
    let readable = text_proxy(bus, object)
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?;
    // 写入前必须直接确认 CharacterCount 为 0；读取层对负计数的兼容处理，
    // 不能成为把未知内容当成空草稿并覆盖的依据。
    match readable.character_count().await {
        Ok(0) => {}
        Ok(n) if n > 0 => return Err(ReadError::DraftNotEmpty),
        _ => return Err(ReadError::DraftEditorUnavailable),
    }
    let proxy = EditableTextProxy::builder(bus)
        .destination(destination.as_str())
        .map_err(|_| ReadError::DraftEditorUnavailable)?
        .path(object.path().as_str())
        .map_err(|_| ReadError::DraftEditorUnavailable)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?;
    // 只设置文本，不发送按键、回车、剪贴板粘贴或“发送”按钮动作。最多尝试一次。
    telemetry::action(false);
    match telemetry::measure("set_text_once", async {
        proxy
            .set_text_contents(text)
            .await
            .map_err(|_| ReadError::DraftOutcomeUnknown)
    })
    .await
    {
        Ok(true) => Ok(()),
        _ => Err(ReadError::DraftOutcomeUnknown),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
