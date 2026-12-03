// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
mod accessibility;
#[cfg(target_os = "linux")]
mod invalidation;
#[cfg(target_os = "linux")]
mod x11;

use std::{
    env, io,
    time::{Duration, Instant},
};

use tokio::sync::{mpsc, oneshot};

use crate::{
    draft::{self, DraftRequest, DraftResult},
    error::ReadError,
    login::{self, LoginMethod, LoginResult, LoginState, LoginStatus, QrImage},
    model::{CurrentMessages, Rect, UiSnapshot},
    send::{self, SendRequest, SendResult},
    telemetry::{self, Context},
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

enum Request {
    Current(usize, Reply<CurrentMessages>),
    Snapshot(Reply<UiSnapshot>),
    Status(Reply<LoginStatus>),
    Qr(Reply<QrImage>),
    Login(LoginMethod, Reply<LoginResult>),
    // 切换会话与读取必须是同一条命令，避免别的请求在两步之间切走当前聊天。
    Read(ReadRequest, Reply<CurrentMessages>),
    Draft(DraftRequest, Reply<DraftResult>),
    Send(SendRequest, Reply<SendResult>),
    #[cfg(test)]
    Gate(oneshot::Sender<()>, oneshot::Receiver<()>, Reply<()>),
}

impl Request {
    fn operation(&self) -> &'static str {
        match self {
            Self::Current(..) => "current",
            #[cfg(test)]
            Self::Gate(..) => "test_gate",
            Self::Snapshot(_) => "snapshot",
            Self::Status(_) => "login_status",
            Self::Qr(_) => "qr",
            Self::Login(..) => "login",
            Self::Read(..) => "read",
            Self::Draft(..) => "draft",
            Self::Send(..) => "send",
        }
    }
    fn canceled(&self) -> bool {
        match self {
            Self::Current(_, reply) => reply.is_closed(),
            #[cfg(test)]
            Self::Gate(_, _, reply) => reply.is_closed(),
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

struct Queued {
    request: Request,
    context: Context,
    enqueued: Instant,
}

struct Completion {
    context: Context,
    operation: &'static str,
    queue_wait_ms: f64,
    started: Instant,
    done: bool,
}
impl Drop for Completion {
    fn drop(&mut self) {
        if !self.done {
            self.context.complete(
                self.operation,
                "interrupted",
                self.queue_wait_ms,
                self.started.elapsed().as_secs_f64() * 1000.0,
                false,
            );
        }
    }
}

fn finish<T>(reply: Reply<T>, result: Result<T, ReadError>, mut completion: Completion) {
    if let Err(error) = &result {
        tracing::warn!(code = error.code(), "UI operation failed");
    }
    let outcome = result.as_ref().err().map_or("ok", |e| e.code());
    let delivered = reply.send(result).is_ok();
    completion.done = true;
    completion.context.complete(
        completion.operation,
        outcome,
        completion.queue_wait_ms,
        completion.started.elapsed().as_secs_f64() * 1000.0,
        delivered,
    );
}

#[derive(Clone)]
pub struct UiService {
    sender: mpsc::Sender<Queued>,
}

impl UiService {
    pub fn start(config: UiConfig) -> Self {
        Self::start_with_index(config, true)
    }

    /// 诊断对照入口：保留相同连接和监听，读取及草稿准备使用完整采集流程。
    pub fn start_full_capture(config: UiConfig) -> Self {
        Self::start_with_index(config, false)
    }

    fn start_with_index(config: UiConfig, reuse_index: bool) -> Self {
        // 只克隆 sender，不创建新 worker；所有 HTTP 调用共享同一个串行执行者。
        let (sender, mut receiver) = mpsc::channel::<Queued>(8);
        tokio::spawn(async move {
            let config = Backend::new(config, reuse_index);
            while let Some(Queued {
                request,
                context,
                enqueued,
            }) = receiver.recv().await
            {
                let wait_ms = enqueued.elapsed().as_secs_f64() * 1000.0;
                if request.canceled() {
                    context.queue("canceled_before_start", wait_ms);
                    continue;
                }
                context.queue("started", wait_ms);
                let completion = Completion {
                    context: context.clone(),
                    operation: request.operation(),
                    queue_wait_ms: wait_ms,
                    started: Instant::now(),
                    done: false,
                };
                // 尚未开始的已取消请求可以跳过；动作开始后，即使 HTTP 断开也要等它结束，
                // 再取下一条命令，避免遗留点击与后续操作交叉。
                context
                    .scope(async {
                        match request {
                            Request::Current(limit, reply) => {
                                let result = match read_capture(&config).await {
                                    Ok(snapshot) => {
                                        telemetry::measure_sync("parse_messages", || {
                                            wechat::read_current(&snapshot, limit)
                                        })
                                    }
                                    Err(e) => Err(e),
                                };
                                finish(reply, result, completion)
                            }
                            #[cfg(test)]
                            Request::Gate(entered, release, reply) => {
                                let _ = entered.send(());
                                let _ = release.await;
                                finish(reply, Ok(()), completion)
                            }
                            Request::Snapshot(reply) => {
                                finish(reply, capture(&config).await, completion)
                            }
                            Request::Status(reply) => finish(
                                reply,
                                capture(&config)
                                    .await
                                    .map(|snapshot| login::status(&snapshot)),
                                completion,
                            ),
                            Request::Qr(reply) => finish(reply, read_qr(&config).await, completion),
                            Request::Login(method, reply) => {
                                finish(reply, start_login(&config, method).await, completion)
                            }
                            Request::Read(request, reply) => {
                                finish(reply, read_target(&config, request).await, completion)
                            }
                            Request::Draft(request, reply) => {
                                finish(reply, prepare_draft(&config, request).await, completion)
                            }
                            Request::Send(request, reply) => {
                                finish(reply, send_message(&config, request).await, completion)
                            }
                        }
                    })
                    .await;
            }
            #[cfg(target_os = "linux")]
            config.session.lock().await.shutdown().await;
        });
        Self { sender }
    }
    async fn dispatch<T>(&self, make: impl FnOnce(Reply<T>) -> Request) -> Result<T, ReadError> {
        let (reply, receiver) = oneshot::channel();
        let context = Context::current();
        // 队列满时立即报告 Busy，避免 HTTP 调用在队列外无限堆积。
        self.sender
            .try_send(Queued {
                request: make(reply),
                context: context.clone(),
                enqueued: Instant::now(),
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    context.queue("rejected_full", 0.0);
                    ReadError::Busy
                }
                mpsc::error::TrySendError::Closed(_) => {
                    context.queue("rejected_closed", 0.0);
                    ReadError::WorkerUnavailable
                }
            })?;
        context.queue("admitted", 0.0);
        receiver.await.map_err(|_| ReadError::WorkerUnavailable)?
    }
    pub async fn snapshot(&self) -> Result<UiSnapshot, ReadError> {
        self.dispatch(Request::Snapshot).await
    }
    pub async fn current_messages(&self, limit: usize) -> Result<CurrentMessages, ReadError> {
        if !(1..=100).contains(&limit) {
            return Err(ReadError::InvalidLimit);
        }
        self.dispatch(|reply| Request::Current(limit, reply)).await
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

async fn read_target(config: &Backend, request: ReadRequest) -> Result<CurrentMessages, ReadError> {
    if let Ok(snapshot) = read_capture(config).await
        && let Ok(selected) = wechat::navigation::select(&snapshot, &request.target)
        && let Ok(messages) = wechat::navigation::read_selected(&snapshot, &selected, request.limit)
    {
        return Ok(messages);
    }
    let snapshot = open_target(config, &request.target).await?;
    telemetry::measure_sync("parse_messages", || {
        wechat::read_current(&snapshot, request.limit)
    })
}

async fn open_target(
    config: &Backend,
    requested: &ConversationTarget,
) -> Result<UiSnapshot, ReadError> {
    telemetry::measure("open_target", async {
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
            telemetry::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
}

async fn prepare_draft(config: &Backend, request: DraftRequest) -> Result<DraftResult, ReadError> {
    telemetry::measure("prepare_draft", async {
        #[cfg(target_os = "linux")]
        if config.reuse_index {
            return prepare_draft_indexed(config, request).await;
        }
        let snapshot = open_target(config, &request.target).await?;
        let expected = draft::prepare(&snapshot, &request.target)?;
        #[cfg(target_os = "linux")]
        let written = config
            .session
            .lock()
            .await
            .set_draft(&request.target, &expected, &request.text)
            .await;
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
            telemetry::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
}

#[cfg(target_os = "linux")]
async fn prepare_draft_indexed(
    config: &Backend,
    request: DraftRequest,
) -> Result<DraftResult, ReadError> {
    let access = tokio::time::timeout(Duration::from_secs(15), async {
        config
            .session
            .lock()
            .await
            .draft_target(&request.target)
            .await
    })
    .await
    .map_err(|_| ReadError::CaptureTimedOut)??;
    let mut access = match access {
        Some(access) => access,
        None => {
            open_target(config, &request.target).await?;
            tokio::time::timeout(Duration::from_secs(15), async {
                config
                    .session
                    .lock()
                    .await
                    .draft_target(&request.target)
                    .await
            })
            .await
            .map_err(|_| ReadError::CaptureTimedOut)??
            .ok_or(ReadError::DraftEditorUnavailable)?
        }
    };
    config.session.lock().await.draft_will_write();
    match access.write(&request.text).await {
        Ok(()) | Err(ReadError::DraftOutcomeUnknown) => {}
        Err(error) => return Err(error),
    }
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Ok(result)) =
            tokio::time::timeout_at(end, access.verify(&request.target, &request.text)).await
        {
            return Ok(result);
        }
        if tokio::time::Instant::now() >= end {
            return Err(ReadError::DraftOutcomeUnknown);
        }
        telemetry::sleep(Duration::from_millis(150)).await;
    }
}

async fn capture(config: &Backend) -> Result<UiSnapshot, ReadError> {
    telemetry::measure("capture", async {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.full().await
            })
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = config;
            Err(ReadError::UnsupportedPlatform)
        }
    })
    .await
}

async fn read_capture(config: &Backend) -> Result<UiSnapshot, ReadError> {
    if !config.reuse_index {
        return capture(config).await;
    }
    telemetry::measure("read_observation", async {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.read().await
            })
            .await
            .unwrap_or(Err(ReadError::CaptureTimedOut))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = config;
            Err(ReadError::UnsupportedPlatform)
        }
    })
    .await
}

async fn send_message(config: &Backend, request: SendRequest) -> Result<SendResult, ReadError> {
    telemetry::measure("send_message", async {
        // 在当前 worker 内直接复用流程，不能重新排队等待自己的草稿任务，否则会死锁或交错。
        prepare_draft(
            config,
            DraftRequest {
                target: request.target.clone(),
                text: request.text.clone(),
            },
        )
        .await?;
        let mut observation = SendObservation::default();
        let before = send_capture(config, &mut observation, true).await?;
        let planned = send::plan(&before, &request.target, &request.text)?;
        x_action(config, planned.button.clone(), XAction::Focus)
            .await
            .map_err(|_| ReadError::SendControlUnavailable)?;
        let fresh = send_capture(config, &mut observation, true).await?;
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
            let snapshot =
                tokio::time::timeout_at(end, send_capture(config, &mut observation, false)).await;
            if let Ok(Ok(after)) = snapshot
                && let Ok(candidate) =
                    send::candidate(&after, &request.target, &request.text, &baseline)
                && outgoing_visual(config, candidate.clone())
                    .await
                    .unwrap_or(false)
            {
                // 状态图标和输入区可能仍在变化，要求两次结构和局部图像核对一致。
                telemetry::sleep(Duration::from_millis(250)).await;
                if let Ok(Ok(stable)) =
                    tokio::time::timeout_at(end, send_capture(config, &mut observation, false))
                        .await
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
            telemetry::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
}

#[derive(Default)]
struct SendObservation {
    #[cfg(target_os = "linux")]
    access: Option<accessibility::SendAccess>,
}

async fn send_capture(
    config: &Backend,
    observation: &mut SendObservation,
    planning: bool,
) -> Result<UiSnapshot, ReadError> {
    #[cfg(target_os = "linux")]
    if config.reuse_index {
        let observed = tokio::time::timeout(Duration::from_secs(15), async {
            if observation.access.is_none() {
                observation.access = Some(config.session.lock().await.send_access().await?);
            }
            observation
                .access
                .as_ref()
                .unwrap()
                .snapshot(planning)
                .await
        })
        .await
        .unwrap_or(Err(ReadError::CaptureTimedOut));
        if let Ok(snapshot) = observed {
            return Ok(snapshot);
        }
        // 回退只读完整采集，绝不重试草稿写入或点击。
        observation.access = None;
        let full = capture(config).await?;
        observation.access = config.session.lock().await.current_send_access().ok();
        return Ok(full);
    }
    let _ = (observation, planning);
    capture(config).await
}

async fn outgoing_visual(config: &Backend, target: Target) -> Result<bool, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let config = config.session.lock().await.bound_config();
        let context = Context::current();
        let queued = Instant::now();
        tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                context.queue("blocking_started", queued.elapsed().as_secs_f64() * 1000.0);
                telemetry::measure_sync("outgoing_visual", || x11::outgoing(&config, &target))
            })
        })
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

async fn x_action(config: &Backend, target: Target, action: XAction) -> Result<Vec<u8>, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let config = {
            let mut session = config.session.lock().await;
            session.invalidate();
            session.bound_config()
        };
        // X11 是阻塞 I/O，放到阻塞线程运行；每条连接自行限制 I/O 总时长。
        // 不能用外层 timeout 丢弃 JoinHandle：阻塞任务不会因此停止，延迟点击仍可能发生。
        let context = Context::current();
        let queued = Instant::now();
        tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                context.queue("blocking_started", queued.elapsed().as_secs_f64() * 1000.0);
                telemetry::measure_sync(
                    match action {
                        XAction::Focus => "x11_focus",
                        XAction::Click => "x11_click",
                        XAction::Qr => "qr_pixels",
                    },
                    || match action {
                        XAction::Focus => x11::focus(&config, &target).map(|_| Vec::new()),
                        XAction::Click => x11::click(&config, &target).map(|_| Vec::new()),
                        XAction::Qr => x11::qr_png(&config, &target),
                    },
                )
            })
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

async fn read_qr(config: &Backend) -> Result<QrImage, ReadError> {
    telemetry::measure("read_qr", async {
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
    })
    .await
}

async fn start_login(config: &Backend, method: LoginMethod) -> Result<LoginResult, ReadError> {
    telemetry::measure("start_login", async {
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
            telemetry::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[tokio::test]
    async fn full_queue_rejects_and_canceled_pending_commands_never_start() {
        let ui = UiService::start(UiConfig::default());
        let (entered, ready) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let copy = ui.clone();
        let running = tokio::spawn(async move {
            copy.dispatch(|reply| Request::Gate(entered, gate, reply))
                .await
        });
        ready.await.unwrap();
        let mut pending = Vec::new();
        for _ in 0..8 {
            let (entered, ready) = oneshot::channel();
            let (_release, gate) = oneshot::channel();
            let (reply, response) = oneshot::channel();
            drop(response); // 取消发生在排队期间；worker 不能运行此命令。
            ui.sender
                .try_send(Queued {
                    request: Request::Gate(entered, gate, reply),
                    context: Context::current(),
                    enqueued: Instant::now(),
                })
                .ok()
                .unwrap();
            pending.push(ready);
        }
        let rejected = ui.snapshot().await;
        assert!(matches!(rejected, Err(ReadError::Busy)));
        release.send(()).unwrap();
        running.await.unwrap().unwrap();
        for ready in pending {
            assert!(ready.await.is_err());
        }
        assert_eq!(ui.sender.capacity(), 8);
    }

    #[tokio::test]
    async fn canceled_active_caller_does_not_release_worker_early() {
        let ui = UiService::start(UiConfig::default());
        let (entered, ready) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let copy = ui.clone();
        let running = tokio::spawn(async move {
            copy.dispatch(|reply| Request::Gate(entered, gate, reply))
                .await
        });
        ready.await.unwrap();
        running.abort();
        let _ = running.await;
        let (next_entered, mut next_ready) = oneshot::channel();
        let (next_release, next_gate) = oneshot::channel();
        let (reply, response) = oneshot::channel();
        ui.sender
            .try_send(Queued {
                request: Request::Gate(next_entered, next_gate, reply),
                context: Context::current(),
                enqueued: Instant::now(),
            })
            .ok()
            .unwrap();
        tokio::task::yield_now().await;
        assert!(matches!(
            next_ready.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        release.send(()).unwrap();
        next_ready.await.unwrap();
        next_release.send(()).unwrap();
        response.await.unwrap().unwrap();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod send_region_tests {
    use super::*;
    use serde_json::json;
    const DRAFT: &str = "发送区域验证草稿🙂";

    async fn probe(
        config: &Backend,
        observation: &mut SendObservation,
        planning: bool,
        label: &'static str,
    ) -> UiSnapshot {
        let context = Context::current();
        let start = Instant::now();
        let result = context
            .scope(send_capture(config, observation, planning))
            .await;
        context.complete(
            label,
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        let snapshot = result.unwrap();
        println!(
            "SEND_REGION_CASE {}",
            json!({"case":label,"elapsed_ms":start.elapsed().as_secs_f64()*1000.0,
            "mode":if snapshot.observation.is_some(){"full_fallback"}else{"regions"}})
        );
        snapshot
    }
    async fn control(config: &Backend, label: &'static str) -> UiSnapshot {
        let context = Context::current();
        let start = Instant::now();
        let result = context.scope(capture(config)).await;
        context.complete(
            label,
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        result.unwrap()
    }
    fn compare(regional: &UiSnapshot, full: &UiSnapshot) {
        let a = wechat::read_current(regional, 100).unwrap();
        let b = wechat::read_current(full, 100).unwrap();
        assert!(a.chat == b.chat, "chat mismatch; titles omitted");
        assert!(
            a.items
                .iter()
                .map(|i| (&i.text, i.text_truncated, i.bounds))
                .collect::<Vec<_>>()
                == b.items
                    .iter()
                    .map(|i| (&i.text, i.text_truncated, i.bounds))
                    .collect::<Vec<_>>(),
            "message mismatch; contents omitted"
        );
        let ea = wechat::current_conversation(regional).unwrap().editor;
        let eb = wechat::current_conversation(full).unwrap().editor;
        assert!(
            ea.text == eb.text && ea.text_truncated == eb.text_truncated && ea.bounds == eb.bounds,
            "editor mismatch; contents omitted"
        );
    }

    #[tokio::test]
    #[ignore = "manual draft-only send-region acceptance; NEVER clicks send"]
    async fn live_regions_without_sending() {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter("info,wechat_ui_daemon::telemetry=debug")
            .try_init()
            .unwrap();
        let config = Backend::new(UiConfig::from_env().unwrap(), true);
        let target = ConversationTarget::FileTransfer {};
        let initial = capture(&config).await.unwrap();
        assert!(wechat::read_current(&initial, 100).unwrap().chat == "文件传输助手");
        draft::prepare(&initial, &target).unwrap();
        let context = Context::current();
        let start = Instant::now();
        let prepared = context
            .scope(prepare_draft(
                &config,
                DraftRequest {
                    target: target.clone(),
                    text: DRAFT.into(),
                },
            ))
            .await;
        context.complete(
            "probe_prepare_draft",
            prepared.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        prepared.unwrap();
        let mut observation = SendObservation::default();
        let first = probe(&config, &mut observation, true, "probe_before_focus").await;
        assert!(first.observation.is_none(), "expected regional path");
        let planned = send::plan(&first, &target, DRAFT).unwrap();
        compare(&first, &control(&config, "full_control_before_focus").await);
        // 只聚焦，不执行 XAction::Click。其余检查与真实发送共用 send_capture。
        x_action(&config, planned.button.clone(), XAction::Focus)
            .await
            .unwrap();
        let fresh = probe(&config, &mut observation, true, "probe_after_focus").await;
        assert!(
            fresh.observation.is_none(),
            "expected regional path after focus"
        );
        let baseline = send::plan(&fresh, &target, DRAFT).unwrap();
        assert!(planned.same_control(&baseline));
        compare(&fresh, &control(&config, "full_control_after_focus").await);
        for label in ["probe_observation_one", "probe_observation_two"] {
            let snapshot = probe(&config, &mut observation, false, label).await;
            assert!(
                snapshot.observation.is_none(),
                "expected regional observation"
            );
            assert!(
                send::candidate(&snapshot, &target, DRAFT, &baseline).is_err(),
                "unsent draft must never be confirmed as sent"
            );
            compare(
                &snapshot,
                &control(
                    &config,
                    if label == "probe_observation_one" {
                        "full_control_observation_one"
                    } else {
                        "full_control_observation_two"
                    },
                )
                .await,
            );
        }
        tokio::time::sleep(Duration::from_millis(5100)).await;
        let expired = probe(&config, &mut observation, true, "probe_expired").await;
        assert!(
            expired
                .observation
                .as_ref()
                .is_some_and(|o| o.mode == "full_capture")
        );
        let system = ConversationTarget::Name {
            name: "微信团队".into(),
        };
        read_target(
            &config,
            ReadRequest {
                target: system,
                limit: 100,
            },
        )
        .await
        .unwrap();
        let switched = probe(&config, &mut observation, false, "probe_changed_chat").await;
        assert!(
            switched.observation.is_some(),
            "changed chat must rediscover"
        );
        assert!(
            send::plan(&switched, &target, DRAFT).is_err(),
            "foreign chat must not produce a send plan"
        );
        read_target(
            &config,
            ReadRequest {
                target: target.clone(),
                limit: 100,
            },
        )
        .await
        .unwrap();
        let restored = capture(&config).await.unwrap();
        let before = wechat::read_current(&initial, 100).unwrap();
        let after = wechat::read_current(&restored, 100).unwrap();
        assert!(
            before.items.iter().map(|i| &i.text).collect::<Vec<_>>()
                == after.items.iter().map(|i| &i.text).collect::<Vec<_>>(),
            "history changed; contents omitted"
        );
        config.session.lock().await.shutdown().await;
        println!(
            "SEND_REGION_RESULT {}",
            json!({"passed":true,"send_clicks":0,"draft_set_calls":1,"history_unchanged":true,"regional_samples":4})
        );
    }
}
