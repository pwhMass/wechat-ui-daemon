// SPDX-License-Identifier: MIT

use crate::{
    error::ReadError,
    linux_process,
    telemetry::{self, Stage},
    ui::UiConfig,
};
use atspi::{
    ObjectRefOwned,
    proxy::accessible::AccessibleProxy,
    zbus::{self, Connection, fdo::DBusProxy, proxy::CacheProperties},
};
use std::time::Duration;

const ROOT: &str = "/org/a11y/atspi/accessible/root";

fn session_address(config: &UiConfig, pid: u32) -> Result<String, ReadError> {
    if let Some(address) = &config.session_bus_address {
        return Ok(address.clone());
    }
    // 已有微信可能不在 daemon 当前 D-Bus 会话中，因此从目标进程获取其实际会话地址。
    let bytes = linux_process::read_environment(pid).map_err(|_| ReadError::SessionUnavailable)?;
    linux_process::env_value(&bytes, b"DBUS_SESSION_BUS_ADDRESS")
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

pub(super) async fn owner_pid(dbus: &DBusProxy<'_>, object: &ObjectRefOwned) -> Option<u32> {
    telemetry::bus_call(
        "application_owner",
        "DBus.GetConnectionUnixProcessID",
        dbus.get_connection_unix_process_id(object.name()?.clone().into()),
    )
    .await
    .ok()
}

pub(super) async fn connect_root(
    config: &UiConfig,
) -> Result<(Connection, ObjectRefOwned, u32), ReadError> {
    let pid = telemetry::measure_sync("find_process", || config.find_process())?;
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
    let address: String = telemetry::bus_call(
        "accessibility_bus",
        "Bus.GetAddress",
        a11y.call("GetAddress", &()),
    )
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
    let applications = telemetry::bus_call(
        "registry",
        "Accessible.GetChildren",
        registry.get_children(),
    )
    .await
    .map_err(|_| ReadError::AccessibilityUnavailable)?;
    // 应用名不能确定进程身份；向总线查询连接所属 PID，只遍历绑定微信注册的根。
    let mut roots = Vec::new();
    for application in applications {
        if owner_pid(&dbus, &application).await == Some(pid) {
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
