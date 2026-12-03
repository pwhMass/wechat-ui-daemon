// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
mod accessibility;
#[cfg(target_os = "linux")]
mod x11;

use std::{env, io, time::Duration};

use tokio::sync::{mpsc, oneshot};

use crate::{
    draft::{self, DraftRequest, DraftResult},
    error::ReadError,
    login::{self, LoginMethod, LoginResult, LoginState, LoginStatus, QrImage},
    model::{CurrentMessages, Rect, UiSnapshot},
    send::{self, SendRequest, SendResult},
    wechat::{self, ConversationTarget, ReadRequest},
};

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

type Reply<T> = oneshot::Sender<Result<T, ReadError>>;

enum Request {
    Snapshot(Reply<UiSnapshot>),
    Status(Reply<LoginStatus>),
    Qr(Reply<QrImage>),
    Login(LoginMethod, Reply<LoginResult>),
    // 切换会话与读取必须是同一条命令，避免别的请求在两步之间切走当前聊天。
    Read(ReadRequest, Reply<CurrentMessages>),
    Draft(DraftRequest, Reply<DraftResult>),
    Send(SendRequest, Reply<SendResult>),
}

impl Request {
    fn canceled(&self) -> bool {
        match self {
            Self::Snapshot(reply) => reply.is_closed(),
            Self::Status(reply) => reply.is_closed(),
            Self::Qr(reply) => reply.is_closed(),
            Self::Login(_, reply) => reply.is_closed(),
            Self::Read(_, reply) => reply.is_closed(),
            Self::Draft(_, reply) => reply.is_closed(),
            Self::Send(_, reply) => reply.is_closed(),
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
        // 只克隆 sender，不创建新 worker；所有 HTTP 调用共享同一个串行执行者。
        let (sender, mut receiver) = mpsc::channel::<Request>(8);
        tokio::spawn(async move {
            while let Some(request) = receiver.recv().await {
                if request.canceled() {
                    continue;
                }
                // 尚未开始的已取消请求可以跳过；动作开始后，即使 HTTP 断开也要等它结束，
                // 再取下一条命令，避免遗留点击与后续操作交叉。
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
                    Request::Read(request, reply) => {
                        finish(reply, read_target(&config, request).await)
                    }
                    Request::Draft(request, reply) => {
                        finish(reply, prepare_draft(&config, request).await)
                    }
                    Request::Send(request, reply) => {
                        finish(reply, send_message(&config, request).await)
                    }
                }
            }
        });
        Self { sender }
    }
    async fn dispatch<T>(&self, make: impl FnOnce(Reply<T>) -> Request) -> Result<T, ReadError> {
        let (reply, receiver) = oneshot::channel();
        // 队列满时立即报告 Busy，避免 HTTP 调用在队列外无限堆积。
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
    pub async fn read_messages(&self, request: ReadRequest) -> Result<CurrentMessages, ReadError> {
        request.validate()?;
        self.dispatch(|reply| Request::Read(request, reply)).await
    }
    pub async fn prepare_draft(&self, request: DraftRequest) -> Result<DraftResult, ReadError> {
        request.validate()?;
        self.dispatch(|reply| Request::Draft(request, reply)).await
    }
    pub async fn send_message(&self, request: SendRequest) -> Result<SendResult, ReadError> {
        request.validate()?;
        self.dispatch(|reply| Request::Send(request, reply)).await
    }
}

async fn read_target(
    config: &UiConfig,
    request: ReadRequest,
) -> Result<CurrentMessages, ReadError> {
    let snapshot = open_target(config, &request.target).await?;
    wechat::read_current(&snapshot, request.limit)
}

async fn open_target(
    config: &UiConfig,
    requested: &ConversationTarget,
) -> Result<UiSnapshot, ReadError> {
    let snapshot = capture(config).await?;
    let selected = wechat::navigation::select(&snapshot, requested)?;
    // 已打开正确目标时直接读；再次点击既无必要，也可能影响客户端的手势判定。
    match wechat::navigation::read_selected(&snapshot, &selected, 1) {
        Ok(_) => return Ok(snapshot),
        Err(ReadError::NoCurrentConversation | ReadError::ConversationNotOpened) => {}
        Err(error) => return Err(error),
    }
    let navigation_error = |error| match error {
        ReadError::WindowChanged => ReadError::ConversationChanged,
        ReadError::ActionOutcomeUnknown => ReadError::ConversationNotOpened,
        other => other,
    };
    x_action(config, selected.control.clone(), XAction::Focus)
        .await
        .map_err(navigation_error)?;
    let fresh = capture(config).await?;
    let ready = wechat::navigation::select(&fresh, requested)?;
    // 聚焦可能改变布局或让列表刷新，旧坐标不能直接继续使用。
    // 允许预览内容更新，但标题、控件位置和窗口必须仍与最初选择一致。
    if !selected.same_location(&ready) || snapshot.pid != fresh.pid {
        return Err(ReadError::ConversationChanged);
    }
    x_action(config, ready.control.clone(), XAction::Click)
        .await
        .map_err(navigation_error)?;
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        // 点击后只观察、不再点击。用同一个截止时间约束后续采集，避免每轮重置预算。
        // 此时失败不代表点击未生效，所以报告结果未确认，交由调用方先检查界面。
        let after = tokio::time::timeout_at(end, capture(config))
            .await
            .map_err(|_| ReadError::ConversationNotOpened)?
            .map_err(|_| ReadError::ConversationNotOpened)?;
        if after.pid != fresh.pid {
            return Err(ReadError::ConversationChanged);
        }
        // 不能只相信新出现的标题；列表中的目标仍需唯一，且未移动或被替换。
        let observed = wechat::navigation::select(&after, requested)?;
        if !ready.same_location(&observed) {
            return Err(ReadError::ConversationChanged);
        }
        match wechat::navigation::read_selected(&after, &observed, 1) {
            Ok(_) => return Ok(after),
            Err(ReadError::NoCurrentConversation | ReadError::ConversationNotOpened) => {}
            Err(error) => return Err(error),
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::ConversationNotOpened);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn prepare_draft(config: &UiConfig, request: DraftRequest) -> Result<DraftResult, ReadError> {
    let snapshot = open_target(config, &request.target).await?;
    let expected = draft::prepare(&snapshot, &request.target)?;
    #[cfg(target_os = "linux")]
    let written = accessibility::set_draft(config, &request.target, &expected, &request.text).await;
    #[cfg(not(target_os = "linux"))]
    let written: Result<(), ReadError> = Err(ReadError::UnsupportedPlatform);

    match written {
        // 即使方法返回超时或 false，内容也可能已改变；只能继续观察，不能再次写入。
        Ok(()) | Err(ReadError::DraftOutcomeUnknown) => {}
        Err(error) => return Err(error),
    }
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Ok(after)) = tokio::time::timeout_at(end, capture(config)).await
            && after.pid == expected.pid
            && let Ok(result) = draft::verify(&after, &request.target, &request.text)
        {
            return Ok(result);
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::DraftOutcomeUnknown);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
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

async fn send_message(config: &UiConfig, request: SendRequest) -> Result<SendResult, ReadError> {
    // 在当前 worker 内直接复用流程，不能重新排队等待自己的草稿任务，否则会死锁或交错。
    prepare_draft(
        config,
        DraftRequest {
            target: request.target.clone(),
            text: request.text.clone(),
        },
    )
    .await?;
    let before = capture(config).await?;
    let planned = send::plan(&before, &request.target, &request.text)?;
    x_action(config, planned.button.clone(), XAction::Focus)
        .await
        .map_err(|_| ReadError::SendControlUnavailable)?;
    let fresh = capture(config).await?;
    let baseline = send::plan(&fresh, &request.target, &request.text)?;
    if !planned.same_control(&baseline) {
        return Err(ReadError::SendControlUnavailable);
    }

    // 从这里开始只允许一次发送点击；响应丢失也不能重发，后续只读观察。
    match x_action(config, baseline.button.clone(), XAction::Click).await {
        Ok(_) | Err(ReadError::ActionOutcomeUnknown) => {}
        Err(ReadError::WindowChanged) => return Err(ReadError::SendControlUnavailable),
        Err(error) => return Err(error),
    }
    let end = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let snapshot = tokio::time::timeout_at(end, capture(config)).await;
        if let Ok(Ok(after)) = snapshot
            && let Ok(candidate) =
                send::candidate(&after, &request.target, &request.text, &baseline)
            && outgoing_visual(config, candidate.clone())
                .await
                .unwrap_or(false)
        {
            // 状态图标和输入区可能仍在变化，要求两次结构和局部图像核对一致。
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Ok(Ok(stable)) = tokio::time::timeout_at(end, capture(config)).await
                && send::candidate(&stable, &request.target, &request.text, &baseline)
                    .is_ok_and(|next| next == candidate)
                && outgoing_visual(config, candidate).await.unwrap_or(false)
            {
                return Ok(send::result(&stable, &baseline, &request.text));
            }
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::SendOutcomeUnknown);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn outgoing_visual(config: &UiConfig, target: Target) -> Result<bool, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let config = config.clone();
        tokio::task::spawn_blocking(move || x11::outgoing(&config, &target))
            .await
            .map_err(|_| ReadError::SendOutcomeUnknown)?
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (config, target);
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
        // X11 是阻塞 I/O，放到阻塞线程运行；每条连接自行限制 I/O 总时长。
        // 不能用外层 timeout 丢弃 JoinHandle：阻塞任务不会因此停止，延迟点击仍可能发生。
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
    // 截图期间页面可能已跳转或二维码控件已变，只有前后目标一致才返回图像。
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
    // 聚焦后重新规划，使用新页面上的按钮位置；页面已自然前进时无需再点击。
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
