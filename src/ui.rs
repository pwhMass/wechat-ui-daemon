// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
mod accessibility;
#[cfg(target_os = "linux")]
mod x11;

use std::{env, io, time::Duration};

use tokio::sync::{mpsc, oneshot};

use crate::{
    error::ReadError,
    login::{self, LoginMethod, LoginResult, LoginState, LoginStatus, QrImage, Target},
    model::UiSnapshot,
};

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

type Reply<T> = oneshot::Sender<Result<T, ReadError>>;

enum Request {
    Snapshot(Reply<UiSnapshot>),
    Status(Reply<LoginStatus>),
    Qr(Reply<QrImage>),
    Login(LoginMethod, Reply<LoginResult>),
}

impl Request {
    fn canceled(&self) -> bool {
        match self {
            Self::Snapshot(reply) => reply.is_closed(),
            Self::Status(reply) => reply.is_closed(),
            Self::Qr(reply) => reply.is_closed(),
            Self::Login(_, reply) => reply.is_closed(),
        }
    }
}

fn finish<T>(reply: Reply<T>, result: Result<T, ReadError>) {
    if let Err(error) = &result {
        tracing::warn!(code = error.code(), "UI operation failed");
    }
    let _ = reply.send(result);
}

#[derive(Clone)]
pub struct UiService {
    sender: mpsc::Sender<Request>,
}

impl UiService {
    pub fn start(config: UiConfig) -> Self {
        let (sender, mut receiver) = mpsc::channel::<Request>(8);
        tokio::spawn(async move {
            while let Some(request) = receiver.recv().await {
                if request.canceled() {
                    continue;
                }
                // Once an action starts, finish it even if the HTTP caller disconnects.
                // Await blocking X11 work to completion before accepting another command.
                match request {
                    Request::Snapshot(reply) => finish(reply, capture(&config).await),
                    Request::Status(reply) => finish(
                        reply,
                        capture(&config)
                            .await
                            .map(|snapshot| login::status(&snapshot)),
                    ),
                    Request::Qr(reply) => finish(reply, read_qr(&config).await),
                    Request::Login(method, reply) => {
                        finish(reply, start_login(&config, method).await)
                    }
                }
            }
        });
        Self { sender }
    }
    async fn dispatch<T>(&self, make: impl FnOnce(Reply<T>) -> Request) -> Result<T, ReadError> {
        let (reply, receiver) = oneshot::channel();
        self.sender
            .try_send(make(reply))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => ReadError::Busy,
                mpsc::error::TrySendError::Closed(_) => ReadError::WorkerUnavailable,
            })?;
        receiver.await.map_err(|_| ReadError::WorkerUnavailable)?
    }
    pub async fn snapshot(&self) -> Result<UiSnapshot, ReadError> {
        self.dispatch(Request::Snapshot).await
    }
    pub async fn login_status(&self) -> Result<LoginStatus, ReadError> {
        self.dispatch(Request::Status).await
    }
    pub async fn login_qr(&self) -> Result<QrImage, ReadError> {
        self.dispatch(Request::Qr).await
    }
    pub async fn start_login(&self, method: LoginMethod) -> Result<LoginResult, ReadError> {
        self.dispatch(|reply| Request::Login(method, reply)).await
    }
}

async fn capture(config: &UiConfig) -> Result<UiSnapshot, ReadError> {
    #[cfg(target_os = "linux")]
    {
        tokio::time::timeout(Duration::from_secs(15), accessibility::capture(config))
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config;
        Err(ReadError::UnsupportedPlatform)
    }
}

#[derive(Clone, Copy)]
enum XAction {
    Focus,
    Click,
    Qr,
}

async fn x_action(
    config: &UiConfig,
    target: Target,
    action: XAction,
) -> Result<Vec<u8>, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let config = config.clone();
        // Each X11 connection enforces its own I/O deadline. Do not detach this
        // task on an outer timeout: a delayed click must never overlap a later job.
        tokio::task::spawn_blocking(move || match action {
            XAction::Focus => x11::focus(&config, &target).map(|_| Vec::new()),
            XAction::Click => x11::click(&config, &target).map(|_| Vec::new()),
            XAction::Qr => x11::qr_png(&config, &target),
        })
        .await
        .map_err(|_| ReadError::ActionOutcomeUnknown)?
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (config, target, action);
        Err(ReadError::UnsupportedPlatform)
    }
}

async fn read_qr(config: &UiConfig) -> Result<QrImage, ReadError> {
    let snapshot = capture(config).await?;
    let target = login::qr_target(&snapshot)?;
    let png = x_action(config, target.clone(), XAction::Qr).await?;
    let after = capture(config).await?;
    if after.pid != snapshot.pid || login::qr_target(&after)? != target {
        return Err(ReadError::WindowChanged);
    }
    Ok(QrImage {
        png,
        captured_at_unix_ms: snapshot.captured_at_unix_ms,
    })
}

async fn start_login(config: &UiConfig, method: LoginMethod) -> Result<LoginResult, ReadError> {
    let snapshot = capture(config).await?;
    let Some((action, target)) = login::plan(&snapshot, method)? else {
        return Ok(LoginResult {
            action: "none",
            status: login::status(&snapshot),
        });
    };
    x_action(config, target.clone(), XAction::Focus).await?;
    let fresh = capture(config).await?;
    let Some((fresh_action, target)) = login::plan(&fresh, method)? else {
        return Ok(LoginResult {
            action: "none",
            status: login::status(&fresh),
        });
    };
    if snapshot.pid != fresh.pid || fresh_action != action {
        return Err(ReadError::WindowChanged);
    }
    x_action(config, target, XAction::Click).await?;
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = tokio::time::timeout_at(end, capture(config))
            .await
            .map_err(|_| ReadError::ActionOutcomeUnknown)?
            .map_err(|_| ReadError::ActionOutcomeUnknown)?;
        let status = login::status(&snapshot);
        let observed = match action {
            "clicked_login" => matches!(
                status.state,
                LoginState::WaitingForConfirmation | LoginState::LoggedIn
            ),
            "shown_qr" | "refreshed_qr" => status.state == LoginState::WaitingForScan,
            _ => false,
        };
        if observed {
            return Ok(LoginResult { action, status });
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::ActionOutcomeUnknown);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
