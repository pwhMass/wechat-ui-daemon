// SPDX-License-Identifier: MIT

use super::capture::Scope;
use crate::{
    model::{Rect, UiNode, UiState},
    telemetry, wechat,
};
use atspi::{
    CoordType, Interface, ObjectRefOwned, Role, State,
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
    scope: Scope,
    control: &'static str,
) -> Result<Option<(UiNode, Vec<ObjectRefOwned>)>, zbus::Error> {
    let Some((node, proxy)) = read_node_properties(bus, object, id, parent, true, control).await?
    else {
        return Ok(None);
    };
    let skip_children = match scope {
        Scope::Navigation => {
            wechat::is_messages_list(&node) || wechat::navigation::is_sidebar(&node)
        }
        Scope::Messages => wechat::navigation::is_sidebar(&node),
        Scope::Full => false,
    };
    let children = if skip_children {
        Vec::new()
    } else {
        telemetry::node_call_on(
            control,
            "Accessible.GetChildren",
            proxy.inner(),
            proxy.get_children(),
        )
        .await?
    };
    Ok(Some((node, children)))
}

pub(super) async fn read_node_properties<'a>(
    bus: &'a Connection,
    object: &'a ObjectRefOwned,
    id: usize,
    parent: Option<usize>,
    read_body: bool,
    control: &'static str,
) -> Result<Option<(UiNode, AccessibleProxy<'a>)>, zbus::Error> {
    if object.name().is_none() {
        return Ok(None);
    }
    let proxy = accessible_proxy(bus, object).await?;
    let role = telemetry::node_call_on(
        control,
        "Accessible.GetRole",
        proxy.inner(),
        proxy.get_role(),
    )
    .await?
    .to_string();
    let state = read_state(&proxy, control).await?;
    // None 表示正常跳过隐藏分支，Err 才是读取失败；失败会写入 issues，防止误报完整快照。
    // application 是逻辑根，即使它本身没有普通控件的可见状态，也需要继续遍历。
    if state.defunct || (role != "application" && (!state.showing || !state.visible)) {
        return Ok(None);
    }
    let interfaces = telemetry::node_call_on(
        control,
        "Accessible.GetInterfaces",
        proxy.inner(),
        proxy.get_interfaces(),
    )
    .await?;
    let bounds = if interfaces.contains(Interface::Component) {
        let bounds = read_screen_bounds(bus, object, control).await?;
        if role != "application" && !bounds.has_area() {
            return Ok(None);
        }
        Some(bounds)
    } else {
        None
    };
    let (name, name_truncated) = capped(
        telemetry::node_call_on(control, "Accessible.Name", proxy.inner(), proxy.name()).await?,
    );
    let (text, text_truncated) = if read_body && interfaces.contains(Interface::Text) {
        read_text(bus, object, control).await?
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

pub(super) async fn read_message_row(
    bus: &Connection,
    object: &ObjectRefOwned,
    id: usize,
    parent: usize,
) -> Result<Option<UiNode>, zbus::Error> {
    let control = "message_row";
    let proxy = accessible_proxy(bus, object).await?;
    let role = telemetry::node_call_on(
        control,
        "Accessible.GetRole",
        proxy.inner(),
        proxy.get_role(),
    )
    .await?;
    if role != Role::ListItem {
        return Ok(None);
    }
    let state = read_state(&proxy, control).await?;
    if state.defunct {
        return Ok(None);
    }
    let (name, name_truncated) = capped(
        telemetry::node_call_on(control, "Accessible.Name", proxy.inner(), proxy.name()).await?,
    );
    // 微信通常把文字放在 Name；仅在这里没有文字时探测 Text 接口。
    let (text, text_truncated) = if name.is_empty()
        && telemetry::node_call_on(
            control,
            "Accessible.GetInterfaces",
            proxy.inner(),
            proxy.get_interfaces(),
        )
        .await?
        .contains(Interface::Text)
    {
        read_text(bus, object, control).await?
    } else {
        (None, false)
    };
    Ok(Some(UiNode {
        id,
        parent: Some(parent),
        role: role.to_string(),
        name,
        name_truncated,
        bounds: None,
        state,
        interfaces: Vec::new(),
        text,
        text_truncated,
    }))
}

pub(super) async fn read_text(
    bus: &Connection,
    object: &ObjectRefOwned,
    control: &'static str,
) -> Result<(Option<String>, bool), zbus::Error> {
    let text = text_proxy(bus, object).await?;
    let count = telemetry::node_call_on(
        control,
        "Text.CharacterCount",
        text.inner(),
        text.character_count(),
    )
    .await?
    .max(0) as usize;
    let body = if count > 0 {
        Some(
            telemetry::node_call_on(
                control,
                "Text.GetText",
                text.inner(),
                text.get_text(0, count.min(MAX_TEXT_CHARS) as i32),
            )
            .await?,
        )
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
    control: &'static str,
) -> Result<Vec<ObjectRefOwned>, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    telemetry::node_call_on(
        control,
        "Accessible.GetChildren",
        proxy.inner(),
        proxy.get_children(),
    )
    .await
}

pub(super) async fn read_name(
    bus: &Connection,
    object: &ObjectRefOwned,
    control: &'static str,
) -> Result<String, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    telemetry::node_call_on(control, "Accessible.Name", proxy.inner(), proxy.name()).await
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

pub(super) async fn read_state(
    proxy: &AccessibleProxy<'_>,
    control: &'static str,
) -> Result<UiState, zbus::Error> {
    let states = telemetry::node_call_on(
        control,
        "Accessible.GetState",
        proxy.inner(),
        proxy.get_state(),
    )
    .await?;
    Ok(UiState {
        showing: states.contains(State::Showing),
        visible: states.contains(State::Visible),
        enabled: states.contains(State::Enabled),
        focused: states.contains(State::Focused),
        editable: states.contains(State::Editable),
        defunct: states.contains(State::Defunct),
    })
}

pub(super) async fn read_screen_bounds(
    bus: &Connection,
    object: &ObjectRefOwned,
    control: &'static str,
) -> Result<Rect, zbus::Error> {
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
    let (x, y, width, height) = telemetry::node_call_on(
        control,
        "Component.GetExtents",
        component.inner(),
        component.get_extents(CoordType::Screen),
    )
    .await?;
    Ok(Rect {
        x,
        y,
        width,
        height,
    })
}

/// 按已知对象引用刷新可见状态和屏幕矩形，角色及接口沿用索引。
pub(super) async fn refresh_visible_node(
    bus: &Connection,
    object: &ObjectRefOwned,
    old: &UiNode,
    control: &'static str,
) -> Result<Option<UiNode>, zbus::Error> {
    let proxy = accessible_proxy(bus, object).await?;
    let state = read_state(&proxy, control).await?;
    if state.defunct || !state.showing || !state.visible {
        return Ok(None);
    }
    let bounds = read_screen_bounds(bus, object, control).await?;
    if !bounds.has_area() {
        return Ok(None);
    }
    let mut node = old.clone();
    node.state = state;
    node.bounds = Some(bounds);
    Ok(Some(node))
}
