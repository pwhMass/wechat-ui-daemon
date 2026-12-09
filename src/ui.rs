// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
mod accessibility;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod auth;
mod commands;
#[cfg(any(target_os = "linux", test))]
mod invalidation;
mod queue;
#[cfg(any(target_os = "linux", test))]
mod startup;
#[cfg(target_os = "linux")]
mod x11;

pub use queue::UiService;

use crate::model::Rect;
use std::{env, io};

// 一次识别得到的操作目标，同时保存控件矩形和所属窗口，用于后续重新定位、核对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub frame: Rect,
    pub frame_name: String,
    pub bounds: Rect,
    pub name: String,
}

// UI 后端的连接信息，不负责启动微信。运行管理器会绑定 PID 和启动时间；
// 仅有 PID 不足以识别进程，因为退出后的 PID 可能被系统复用。
#[derive(Clone, Default)]
pub struct UiConfig {
    pub pid: Option<u32>,
    pub session_bus_address: Option<String>,
    #[cfg(target_os = "linux")]
    pub(crate) process_start_time: Option<u64>,
}

impl UiConfig {
    // 保留给库调用与诊断工具；正式 daemon 的连接信息由运行管理器提供。
    pub fn from_env() -> Result<Self, io::Error> {
        fn value(key: &str) -> Result<Option<String>, io::Error> {
            match env::var(key) {
                Ok(value) => Ok(Some(value)),
                Err(env::VarError::NotPresent) => Ok(None),
                Err(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
            }
        }
        let pid = value("WECHAT_UI_PID")?
            .map(|value| {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|pid| *pid > 0)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "invalid WECHAT_UI_PID")
                    })
            })
            .transpose()?;
        Ok(Self {
            pid,
            session_bus_address: value("WECHAT_UI_SESSION_BUS_ADDRESS")?,
            #[cfg(target_os = "linux")]
            process_start_time: None,
        })
    }

    #[cfg(target_os = "linux")]
    fn find_process(&self) -> Result<u32, crate::error::ReadError> {
        crate::linux_process::find_wechat(self.pid, self.process_start_time)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn bound_to(pid: u32, address: Option<String>) -> io::Result<Self> {
        Ok(Self {
            pid: Some(pid),
            session_bus_address: address,
            process_start_time: Some(crate::linux_process::start_time(pid)?),
        })
    }
}

struct Backend {
    reuse_index: bool,
    login: std::sync::Arc<auth::LoginSession>,
    #[cfg(target_os = "linux")]
    session: tokio::sync::Mutex<accessibility::Session>,
}
impl Backend {
    #[cfg(all(test, target_os = "linux"))]
    fn new(config: UiConfig, reuse_index: bool) -> Self {
        Self::with_login(config, reuse_index, std::sync::Arc::default())
    }
    fn with_login(
        config: UiConfig,
        reuse_index: bool,
        login: std::sync::Arc<auth::LoginSession>,
    ) -> Self {
        #[cfg(not(target_os = "linux"))]
        let _ = config;
        Self {
            #[cfg(target_os = "linux")]
            session: tokio::sync::Mutex::new(accessibility::Session::with_login(
                config,
                login.clone(),
            )),
            reuse_index,
            login,
        }
    }
}
