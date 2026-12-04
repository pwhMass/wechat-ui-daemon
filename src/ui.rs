// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
mod accessibility;
mod commands;
#[cfg(target_os = "linux")]
mod invalidation;
mod queue;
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
    pub(crate) fn bound_to(pid: u32, address: Option<String>) -> io::Result<Self> {
        Ok(Self {
            pid: Some(pid),
            session_bus_address: address,
            process_start_time: Some(process_start_time(pid)?),
        })
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn process_start_time(pid: u32) -> io::Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // stat 的第 2 字段 comm 可含空格和括号，不能直接按空格切整行。
    // 最后一个 ") " 之后从第 3 字段 state 开始，第 22 字段 starttime 的偏移为 19。
    stat.rsplit_once(") ")
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| io::Error::other("cannot read process start identity"))
}

struct Backend {
    reuse_index: bool,
    #[cfg(target_os = "linux")]
    session: tokio::sync::Mutex<accessibility::Session>,
}
impl Backend {
    fn new(config: UiConfig, reuse_index: bool) -> Self {
        #[cfg(not(target_os = "linux"))]
        let _ = config;
        Self {
            #[cfg(target_os = "linux")]
            session: tokio::sync::Mutex::new(accessibility::Session::new(config)),
            reuse_index,
        }
    }
}
