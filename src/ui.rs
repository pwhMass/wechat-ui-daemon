// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
mod accessibility;

use std::{env, io, time::Duration};

use tokio::sync::{mpsc, oneshot};

use crate::{error::ReadError, model::UiSnapshot};

#[derive(Clone, Default)]
pub struct UiConfig {
    pub pid: Option<u32>,
    pub session_bus_address: Option<String>,
    #[cfg(target_os = "linux")]
    pub(crate) process_start_time: Option<u64>,
}

impl UiConfig {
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
    stat.rsplit_once(") ")
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| io::Error::other("cannot read process start identity"))
}

struct CaptureRequest {
    reply: oneshot::Sender<Result<UiSnapshot, ReadError>>,
}

#[derive(Clone)]
pub struct UiService {
    sender: mpsc::Sender<CaptureRequest>,
}

impl UiService {
    pub fn start(config: UiConfig) -> Self {
        let (sender, mut receiver) = mpsc::channel::<CaptureRequest>(8);
        tokio::spawn(async move {
            while let Some(request) = receiver.recv().await {
                if request.reply.is_closed() {
                    continue;
                }
                let result = tokio::time::timeout(Duration::from_secs(15), capture(&config))
                    .await
                    .unwrap_or(Err(ReadError::CaptureTimedOut));
                if let Err(error) = &result {
                    tracing::warn!(code = error.code(), "read-only UI capture failed");
                }
                let _ = request.reply.send(result);
            }
        });
        Self { sender }
    }

    pub async fn snapshot(&self) -> Result<UiSnapshot, ReadError> {
        let (reply, receiver) = oneshot::channel();
        self.sender
            .try_send(CaptureRequest { reply })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => ReadError::Busy,
                mpsc::error::TrySendError::Closed(_) => ReadError::WorkerUnavailable,
            })?;
        receiver.await.map_err(|_| ReadError::WorkerUnavailable)?
    }
}

#[cfg(target_os = "linux")]
async fn capture(config: &UiConfig) -> Result<UiSnapshot, ReadError> {
    accessibility::capture(config).await
}

#[cfg(not(target_os = "linux"))]
async fn capture(_config: &UiConfig) -> Result<UiSnapshot, ReadError> {
    Err(ReadError::UnsupportedPlatform)
}
