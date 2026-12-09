// SPDX-License-Identifier: MIT

use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

use super::{
    Backend, UiConfig,
    commands::{
        capture, prepare_draft, read_capture, read_qr, read_target, send_file, send_image,
        send_message, start_login,
    },
};
use crate::{
    draft::{DraftRequest, DraftResult},
    error::ReadError,
    file_send::{FileRequest, FileResult},
    image_send::{ImageRequest, ImageResult},
    login::{self, LoginMethod, LoginResult, LoginStatus, QrImage},
    model::{CurrentMessages, UiSnapshot},
    send::{SendRequest, SendResult},
    telemetry::{self, Context},
    wechat::{self, ReadRequest},
};

type Reply<T> = oneshot::Sender<Result<T, ReadError>>;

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
    Image(ImageRequest, Reply<ImageResult>),
    File(FileRequest, Reply<FileResult>),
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
            Self::Image(..) => "send_image",
            Self::File(..) => "send_file",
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
            Self::Image(_, reply) => reply.is_closed(),
            Self::File(_, reply) => reply.is_closed(),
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
        Self::start_worker(config, reuse_index, false)
    }

    /// 正式 daemon 启用首次介绍窗口自动收尾。库与诊断入口继续保持被动。
    #[cfg(target_os = "linux")]
    pub fn start_with_intro_cleanup(config: UiConfig) -> Self {
        Self::start_worker(config, true, true)
    }

    fn start_worker(config: UiConfig, reuse_index: bool, auto_intro: bool) -> Self {
        // 只克隆 sender，不创建新 worker；所有 HTTP 调用共享同一个串行执行者。
        let (sender, mut receiver) = mpsc::channel::<Queued>(8);
        tokio::spawn(async move {
            let config = Backend::new(config, reuse_index);
            #[cfg(target_os = "linux")]
            let startup = if auto_intro {
                let signal = std::sync::Arc::new(super::startup::Startup::new());
                config.session.lock().await.enable_startup(signal.clone());
                Some(signal)
            } else {
                None
            };
            #[cfg(not(target_os = "linux"))]
            let _ = auto_intro;
            loop {
                // 关闭 HTTP 服务后不再启动新的自动动作；已经执行的动作仍会先收尾。
                if receiver.is_closed() && receiver.is_empty() {
                    break;
                }
                #[cfg(target_os = "linux")]
                let queued = tokio::select! {
                    biased;
                    () = async {
                        match &startup {
                            Some(signal) => signal.notified().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Some(signal) = &startup && signal.armed() {
                            let context = Context::current();
                            let started = Instant::now();
                            let result = context.scope(super::commands::intro::dismiss(&config, signal)).await;
                            context.complete("startup_intro", result.as_ref().err().map_or("ok", |e|e.code()), 0.0, started.elapsed().as_secs_f64()*1000.0, true);
                            if let Err(error) = result {
                                tracing::warn!(code=error.code(), "first-run introduction check did not complete");
                            }
                        }
                        continue;
                    },
                    queued = receiver.recv() => queued,
                };
                #[cfg(not(target_os = "linux"))]
                let queued = receiver.recv().await;
                let Some(Queued {
                    request,
                    context,
                    enqueued,
                }) = queued
                else {
                    break;
                };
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
                                // 发送的多阶段 Future 单独分配，避免撑大整个队列任务的栈帧。
                                let result = Box::pin(send_message(&config, request)).await;
                                finish(reply, result, completion)
                            }
                            Request::Image(request, reply) => {
                                let result = Box::pin(send_image(&config, request)).await;
                                finish(reply, result, completion)
                            }
                            Request::File(request, reply) => {
                                let result = Box::pin(send_file(&config, request)).await;
                                finish(reply, result, completion)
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
        wechat::validate_limit(limit)?;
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
    pub async fn send_image(&self, request: ImageRequest) -> Result<ImageResult, ReadError> {
        self.dispatch(|reply| Request::Image(request, reply)).await
    }
    pub async fn send_file(&self, request: FileRequest) -> Result<FileResult, ReadError> {
        self.dispatch(|reply| Request::File(request, reply)).await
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
