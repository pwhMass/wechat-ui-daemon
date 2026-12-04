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

use tokio::sync::{mpsc, oneshot, watch};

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
                            Request::Draft(request, reply) => finish(
                                reply,
                                prepare_draft(&config, request)
                                    .await
                                    .map(|draft| draft.result),
                                completion,
                            ),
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

struct PreparedDraft {
    result: DraftResult,
    editor: draft::Editor,
}

async fn prepare_draft(
    config: &Backend,
    request: DraftRequest,
) -> Result<PreparedDraft, ReadError> {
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
                return Ok(PreparedDraft {
                    result,
                    editor: expected,
                });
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
) -> Result<PreparedDraft, ReadError> {
    let (mut access, _) = write_draft_indexed(config, &request.target, &request.text).await?;
    let result = verify_draft_indexed(&mut access, &request.target, &request.text).await?;
    Ok(PreparedDraft {
        result,
        editor: access.into_editor(),
    })
}

#[cfg(target_os = "linux")]
async fn write_draft_indexed(
    config: &Backend,
    target: &ConversationTarget,
    text: &str,
) -> Result<(accessibility::DraftAccess, bool), ReadError> {
    let access = tokio::time::timeout(Duration::from_secs(15), async {
        config.session.lock().await.draft_target(target).await
    })
    .await
    .map_err(|_| ReadError::CaptureTimedOut)??;
    let access = match access {
        Some(access) => access,
        None => {
            open_target(config, target).await?;
            tokio::time::timeout(Duration::from_secs(15), async {
                config.session.lock().await.draft_target(target).await
            })
            .await
            .map_err(|_| ReadError::CaptureTimedOut)??
            .ok_or(ReadError::DraftEditorUnavailable)?
        }
    };
    config.session.lock().await.invalidate_messages();
    let acknowledged = match access.write(text).await {
        Ok(()) => true,
        Err(ReadError::DraftOutcomeUnknown) => false,
        Err(error) => return Err(error),
    };
    Ok((access, acknowledged))
}

#[cfg(target_os = "linux")]
async fn verify_draft_indexed(
    access: &mut accessibility::DraftAccess,
    target: &ConversationTarget,
    text: &str,
) -> Result<DraftResult, ReadError> {
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Ok(result)) = tokio::time::timeout_at(end, access.verify(target, text)).await {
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

async fn prepare_send_draft(
    config: &Backend,
    request: &SendRequest,
) -> Result<draft::Editor, ReadError> {
    #[cfg(target_os = "linux")]
    if config.reuse_index {
        return telemetry::measure("prepare_draft", async {
            let (mut access, acknowledged) =
                write_draft_indexed(config, &request.target, &request.text).await?;
            // 正常写入后，聚焦后的发送计划会核对正文。写入结果不明时，先只读等待，绝不重写。
            if !acknowledged {
                verify_draft_indexed(&mut access, &request.target, &request.text).await?;
            }
            Ok(access.into_editor())
        })
        .await;
    }
    let prepared = prepare_draft(
        config,
        DraftRequest {
            target: request.target.clone(),
            text: request.text.clone(),
        },
    )
    .await?;
    Ok(prepared.editor)
}

async fn send_message(config: &Backend, request: SendRequest) -> Result<SendResult, ReadError> {
    telemetry::measure("send_message", async {
        // 在当前 worker 内直接复用流程，不能重新排队等待自己的草稿任务，否则会死锁或交错。
        let prepared = prepare_send_draft(config, &request).await?;
        let mut observation = focus_draft_window(config, &prepared).await?;
        let (planned, regional) = capture_send_plan(config, &mut observation, &request).await?;
        if !planned.matches_draft_window(&prepared) {
            #[cfg(target_os = "linux")]
            config.session.lock().await.invalidate();
            return Err(ReadError::SendControlUnavailable);
        }
        #[cfg(target_os = "linux")]
        let editor = match bind_send_editor(config, &observation, &planned.editor, regional).await {
            Ok(editor) => editor,
            Err(error) => {
                config.session.lock().await.invalidate();
                return Err(error);
            }
        };
        #[cfg(not(target_os = "linux"))]
        let _ = regional;

        // 点击前订阅。每次读取前标记已知通知，读取期间收到的通知仍可立即唤醒下一轮。
        #[cfg(target_os = "linux")]
        let mut updates = config.session.lock().await.send_updates();
        #[cfg(not(target_os = "linux"))]
        let mut updates: Option<watch::Receiver<()>> = None;

        // 从这里开始只允许一次发送点击；响应丢失也不能重发，后续只读观察。
        match x_action(config, planned.button, XAction::SendClick).await {
            Ok(_) | Err(ReadError::ActionOutcomeUnknown) => {}
            Err(ReadError::WindowChanged) => return Err(ReadError::SendControlUnavailable),
            Err(error) => return Err(error),
        }
        let end = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            let sampled_at = tokio::time::Instant::now();
            if let Some(receiver) = &mut updates {
                receiver.borrow_and_update();
            }
            #[cfg(target_os = "linux")]
            let observed = tokio::time::timeout_at(end, editor.cleared_at()).await;
            #[cfg(not(target_os = "linux"))]
            let observed: Result<
                Result<Option<u64>, ReadError>,
                tokio::time::error::Elapsed,
            > = Ok(Err(ReadError::UnsupportedPlatform));
            match observed {
                Ok(Ok(Some(at))) => {
                    return Ok(send::accepted(
                        planned.editor.control.name,
                        &request.text,
                        at,
                    ));
                }
                Ok(Err(
                    ReadError::ConversationChanged
                    | ReadError::ProcessNotFound
                    | ReadError::SendOutcomeUnknown,
                ))
                | Err(_) => break,
                _ => {}
            }
            if tokio::time::Instant::now() >= end {
                break;
            }
            wait_for_send_update(&mut updates, sampled_at, end).await;
        }
        #[cfg(target_os = "linux")]
        config.session.lock().await.invalidate();
        Err(ReadError::SendOutcomeUnknown)
    })
    .await
}

async fn wait_for_send_update(
    updates: &mut Option<watch::Receiver<()>>,
    sampled_at: tokio::time::Instant,
    end: tokio::time::Instant,
) -> bool {
    let started = tokio::time::Instant::now();
    let retry_at = (started + Duration::from_millis(150)).min(end);
    let mut by_event = false;
    if let Some(receiver) = updates {
        match tokio::time::timeout_at(retry_at, receiver.changed()).await {
            Ok(Ok(())) => {
                by_event = true;
                // 合并短时间内的文本删除通知，避免重复读取输入框。
                let earliest = (sampled_at + Duration::from_millis(10)).min(retry_at);
                tokio::time::sleep_until(earliest).await;
            }
            Ok(Err(_)) => {
                *updates = None;
                tokio::time::sleep_until(retry_at).await;
            }
            Err(_) => {}
        }
    } else {
        tokio::time::sleep_until(retry_at).await;
    }
    Context::current().stage(
        "send_confirmation_wait",
        if by_event { "event" } else { "timer" },
        started.elapsed().as_secs_f64() * 1000.0,
    );
    by_event
}

#[derive(Default)]
struct SendObservation {
    #[cfg(target_os = "linux")]
    access: Option<accessibility::SendAccess>,
}

async fn focus_draft_window(
    config: &Backend,
    editor: &draft::Editor,
) -> Result<SendObservation, ReadError> {
    // 聚焦前不采集控件。发送聚焦后仍须用现有定位实时核对输入框与发送按钮。
    let observation = SendObservation {
        #[cfg(target_os = "linux")]
        access: if config.reuse_index {
            config.session.lock().await.current_send_access().ok()
        } else {
            None
        },
    };
    let mut window = editor.control.clone();
    window.bounds = window.frame;
    x_action(config, window, XAction::SendFocus)
        .await
        .map_err(|_| ReadError::SendControlUnavailable)?;
    Ok(observation)
}

async fn capture_send_plan(
    config: &Backend,
    observation: &mut SendObservation,
    request: &SendRequest,
) -> Result<(send::SendPlan, bool), ReadError> {
    let fresh = send_capture(config, observation, request.text.encode_utf16().count()).await?;
    let regional = fresh.observation.is_none();
    match send::plan(&fresh, &request.target, &request.text) {
        #[cfg(target_os = "linux")]
        Err(_) if config.reuse_index && regional => {
            // 定位快照中的父链可能已失效。仅在点击前用完整采集重新核对。
            let full = full_send_capture(config, observation).await?;
            Ok((send::plan(&full, &request.target, &request.text)?, false))
        }
        result => Ok((result?, regional)),
    }
}

#[cfg(target_os = "linux")]
async fn bind_send_editor(
    config: &Backend,
    observation: &SendObservation,
    editor: &draft::Editor,
    regional: bool,
) -> Result<accessibility::SendEditor, ReadError> {
    if regional {
        return observation
            .access
            .as_ref()
            .ok_or(ReadError::SendControlUnavailable)?
            .send_editor(editor);
    }
    config.session.lock().await.current_send_editor(editor)
}

async fn send_capture(
    config: &Backend,
    observation: &mut SendObservation,
    expected_count: usize,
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
                .snapshot(expected_count)
                .await
        })
        .await
        .unwrap_or(Err(ReadError::CaptureTimedOut));
        match observed {
            Ok(snapshot) => return Ok(snapshot),
            Err(ReadError::DraftOutcomeUnknown) => return Err(ReadError::DraftOutcomeUnknown),
            Err(_) => {}
        }
        // 回退只读完整采集，绝不重试草稿写入或点击。
        return full_send_capture(config, observation).await;
    }
    let _ = (observation, expected_count);
    capture(config).await
}

#[cfg(target_os = "linux")]
async fn full_send_capture(
    config: &Backend,
    observation: &mut SendObservation,
) -> Result<UiSnapshot, ReadError> {
    observation.access = None;
    let full = capture(config).await?;
    observation.access = config.session.lock().await.current_send_access().ok();
    Ok(full)
}

#[derive(Clone, Copy)]
enum XAction {
    Focus,
    Click,
    SendFocus,
    SendClick,
    Qr,
}

#[cfg(target_os = "linux")]
impl XAction {
    fn keeps_write_index(self) -> bool {
        matches!(self, Self::SendFocus | Self::SendClick)
    }

    fn invalidate_before(self, session: &mut accessibility::Session) {
        if self.keeps_write_index() {
            session.invalidate_messages();
        } else {
            session.invalidate();
        }
    }
}

async fn x_action(config: &Backend, target: Target, action: XAction) -> Result<Vec<u8>, ReadError> {
    #[cfg(target_os = "linux")]
    {
        let bound_config = {
            let mut session = config.session.lock().await;
            action.invalidate_before(&mut session);
            session.bound_config()
        };
        // X11 是阻塞 I/O，放到阻塞线程运行；每条连接自行限制 I/O 总时长。
        // 不能用外层 timeout 丢弃 JoinHandle：阻塞任务不会因此停止，延迟点击仍可能发生。
        let context = Context::current();
        let queued = Instant::now();
        let result = tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                context.queue("blocking_started", queued.elapsed().as_secs_f64() * 1000.0);
                telemetry::measure_sync(
                    match action {
                        XAction::Focus | XAction::SendFocus => "x11_focus",
                        XAction::Click | XAction::SendClick => "x11_click",
                        XAction::Qr => "qr_pixels",
                    },
                    || match action {
                        XAction::Focus | XAction::SendFocus => {
                            x11::focus(&bound_config, &target).map(|_| Vec::new())
                        }
                        XAction::Click | XAction::SendClick => {
                            x11::click(&bound_config, &target).map(|_| Vec::new())
                        }
                        XAction::Qr => x11::qr_png(&bound_config, &target),
                    },
                )
            })
        })
        .await
        .unwrap_or(Err(ReadError::ActionOutcomeUnknown));
        if action.keeps_write_index() && result.is_err() {
            config.session.lock().await.invalidate();
        }
        result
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
mod send_wait_tests {
    use super::*;
    use tokio::time::Instant;

    #[tokio::test]
    async fn notification_during_observation_wakes_the_next_read_once() {
        let (sender, mut receiver) = watch::channel(());
        receiver.borrow_and_update();
        sender.send_replace(());
        sender.send_replace(());
        let mut updates = Some(receiver);
        let now = Instant::now();
        assert!(wait_for_send_update(&mut updates, now, now + Duration::from_secs(1)).await);
        assert!(!updates.as_mut().unwrap().has_changed().unwrap());
    }

    #[tokio::test]
    async fn closed_channel_returns_to_the_timer() {
        let (sender, receiver) = watch::channel(());
        drop(sender);
        let mut updates = Some(receiver);
        let now = Instant::now();
        assert!(!wait_for_send_update(&mut updates, now, now + Duration::from_millis(1)).await);
        assert!(updates.is_none());
    }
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
    const DRAFT: &str = "发送区域验证草稿🙂";

    async fn probe_editor(
        editor: &accessibility::SendEditor,
        label: &'static str,
    ) -> Result<Option<u64>, ReadError> {
        let context = Context::current();
        let start = Instant::now();
        let result = context.scope(editor.cleared_at()).await;
        context.complete(
            label,
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        result
    }

    async fn probe_draft_lookup(
        config: &Backend,
        target: &ConversationTarget,
        label: &'static str,
    ) {
        let context = Context::current();
        let start = Instant::now();
        let result = context
            .scope(async { config.session.lock().await.draft_target(target).await })
            .await;
        context.complete(
            label,
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        assert!(result.unwrap().is_some());
    }

    #[tokio::test]
    #[ignore = "manual draft-only send-control acceptance; NEVER clicks send"]
    async fn live_regions_without_sending() {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter("info,wechat_ui_daemon::telemetry=debug")
            .try_init()
            .unwrap();
        let config = Backend::new(UiConfig::from_env().unwrap(), true);
        let request = SendRequest {
            target: ConversationTarget::FileTransfer {},
            text: DRAFT.into(),
        };
        let initial = capture(&config).await.unwrap();
        let initial_editor = draft::prepare(&initial, &request.target).unwrap();
        assert!(initial_editor.control.name == "文件传输助手");
        let editor = config
            .session
            .lock()
            .await
            .current_send_editor(&initial_editor)
            .unwrap();
        assert!(
            probe_editor(&editor, "probe_empty_editor")
                .await
                .unwrap()
                .is_some()
        );
        let prepared = prepare_send_draft(&config, &request).await.unwrap();
        let mut observation = focus_draft_window(&config, &prepared).await.unwrap();
        let context = Context::current();
        let start = Instant::now();
        let result = context
            .scope(capture_send_plan(&config, &mut observation, &request))
            .await;
        context.complete(
            "probe_after_focus",
            result.as_ref().err().map_or("ok", |e| e.code()),
            0.0,
            start.elapsed().as_secs_f64() * 1000.0,
            true,
        );
        let (planned, regional) = result.unwrap();
        assert!(regional && planned.matches_draft_window(&prepared));
        let editor = bind_send_editor(&config, &observation, &planned.editor, regional)
            .await
            .unwrap();
        assert!(
            probe_editor(&editor, "probe_pending_editor")
                .await
                .unwrap()
                .is_none()
        );
        // 测试发送点击的缓存策略，不实际调用 X11 点击。
        XAction::SendClick.invalidate_before(&mut *config.session.lock().await);
        probe_draft_lookup(&config, &request.target, "probe_retained_draft_lookup").await;
        let full = capture(&config).await.unwrap();
        let control = send::plan(&full, &request.target, &request.text).unwrap();
        assert!(planned.button == control.button && control.matches_draft_window(&prepared));
        let full_editor = bind_send_editor(&config, &observation, &control.editor, false)
            .await
            .unwrap();
        assert!(
            probe_editor(&full_editor, "probe_full_editor")
                .await
                .unwrap()
                .is_none()
        );

        x_action(&config, planned.button, XAction::Focus)
            .await
            .unwrap();
        probe_draft_lookup(&config, &request.target, "probe_invalidated_draft_lookup").await;

        let mut updates = config.session.lock().await.send_updates();
        assert!(updates.is_some(), "expected a live AT-SPI subscription");
        let before_switch = tokio::time::Instant::now();
        read_target(
            &config,
            ReadRequest {
                target: ConversationTarget::Name {
                    name: "微信团队".into(),
                },
                limit: 100,
            },
        )
        .await
        .unwrap();
        assert!(
            wait_for_send_update(
                &mut updates,
                before_switch,
                tokio::time::Instant::now() + Duration::from_secs(1)
            )
            .await
        );
        assert!(matches!(
            probe_editor(&editor, "probe_changed_chat").await,
            Err(ReadError::ConversationChanged)
        ));
        read_target(
            &config,
            ReadRequest {
                target: request.target,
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
            "SEND_REGION_RESULT {{\"passed\":true,\"send_clicks\":0,\"history_unchanged\":true}}"
        );
    }
}
