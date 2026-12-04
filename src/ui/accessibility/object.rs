// SPDX-License-Identifier: MIT

use crate::{
    model::{Rect, UiNode, UiState},
    telemetry,
};
use atspi::{
    CoordType, Interface, ObjectRefOwned, State,
    proxy::{accessible::AccessibleProxy, component::ComponentProxy, text::TextProxy},
    zbus::{self, Connection, proxy::CacheProperties},
};

const MAX_TEXT_CHARS: usize = 4096;

fn capped(text: String) -> (String, bool) {
    if text.chars().count() > MAX_TEXT_CHARS {
        (text.chars().take(MAX_TEXT_CHARS).collect(), true)
    } else {
        (text, false)
    }
}

pub(super) async fn read_node(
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

pub(super) async fn read_node_properties<'a>(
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

pub(super) async fn read_text(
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

pub(super) async fn text_proxy<'a>(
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

pub(super) async fn read_children(
    bus: &Connection,
    object: &ObjectRefOwned,
) -> Result<Vec<ObjectRefOwned>, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    telemetry::node_call(proxy.get_children()).await
}

pub(super) async fn read_name(
    bus: &Connection,
    object: &ObjectRefOwned,
) -> Result<String, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    telemetry::node_call(proxy.name()).await
}

pub(super) async fn accessible_proxy<'a>(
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
pub(super) async fn read_container(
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
