// SPDX-License-Identifier: MIT

//! 单调时钟计时，不改变 UI 队列、超时或重试语义。日志只包含状态、计数及受限关联 ID。
use std::{
    future::Future,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::error::ReadError;
use axum::{
    Router,
    extract::{MatchedPath, Request},
    middleware::{self, Next},
    response::Response,
};

tokio::task_local! { static CONTEXT: Context; }
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct Stats {
    region_refreshes: u64,
    region_nodes: u64,
    captures: u64,
    nodes: u64,
    issues: u64,
    truncated: bool,
    node_dbus_calls: u64,
    node_dbus_errors: u64,
    node_dbus_ms: f64,
    sleeps: u64,
    sleep_ms: f64,
    draft_write_attempted: bool,
    send_click_attempted: bool,
    error_stage: &'static str,
}

#[derive(Clone)]
pub(crate) struct Context {
    request_id: String,
    run_id: String,
    case_id: String,
    client_request_id: String,
    enabled: bool,
    stats: Arc<Mutex<Stats>>,
}

impl Context {
    fn new(run_id: String, case_id: String, client_request_id: String) -> Self {
        static PREFIX: OnceLock<String> = OnceLock::new();
        let prefix = PREFIX.get_or_init(|| {
            format!(
                "{:x}-{:x}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            )
        });
        Self {
            request_id: format!("{prefix}-{:x}", NEXT_ID.fetch_add(1, Ordering::Relaxed)),
            run_id,
            case_id,
            client_request_id,
            enabled: tracing::enabled!(target: "wechat_ui_daemon::telemetry", tracing::Level::DEBUG),
            stats: Arc::new(Mutex::new(Stats::default())),
        }
    }

    pub(crate) fn current() -> Self {
        CONTEXT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::new(String::new(), String::new(), String::new()))
    }

    pub(crate) async fn scope<T>(&self, future: impl Future<Output = T>) -> T {
        CONTEXT.scope(self.clone(), future).await
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn sync_scope<T>(&self, action: impl FnOnce() -> T) -> T {
        CONTEXT.sync_scope(self.clone(), action)
    }

    fn update(&self, action: impl FnOnce(&mut Stats)) {
        if self.enabled {
            action(&mut self.stats.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    pub(crate) fn queue(&self, outcome: &'static str, wait_ms: f64) {
        tracing::debug!(target: "wechat_ui_daemon::telemetry", event="queue", request_id=%self.request_id,
            run_id=%self.run_id, case_id=%self.case_id, client_request_id=%self.client_request_id, outcome, wait_ms);
    }

    pub(crate) fn stage(&self, stage: &'static str, outcome: &'static str, elapsed_ms: f64) {
        tracing::debug!(target: "wechat_ui_daemon::telemetry", event="stage", request_id=%self.request_id,
            run_id=%self.run_id, case_id=%self.case_id, client_request_id=%self.client_request_id, stage, outcome, elapsed_ms);
    }

    pub(crate) fn complete(
        &self,
        operation: &'static str,
        outcome: &'static str,
        queue_wait_ms: f64,
        elapsed_ms: f64,
        reply_delivered: bool,
    ) {
        if !self.enabled {
            return;
        }
        let s = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        tracing::debug!(target: "wechat_ui_daemon::telemetry", event="ui_complete", request_id=%self.request_id,
            run_id=%self.run_id, case_id=%self.case_id, client_request_id=%self.client_request_id,
            operation, outcome, queue_wait_ms, ui_operation_ms=elapsed_ms, reply_delivered,
            capture_count=s.captures, node_count_total=s.nodes, capture_issue_count=s.issues, truncated=s.truncated,
            region_refresh_count=s.region_refreshes, region_node_reads=s.region_nodes,
            node_dbus_call_count=s.node_dbus_calls, node_dbus_error_count=s.node_dbus_errors, node_dbus_ms=s.node_dbus_ms,
            sleep_count=s.sleeps, sleep_ms=s.sleep_ms, draft_write_attempted=s.draft_write_attempted,
            send_click_attempted=s.send_click_attempted, error_stage=s.error_stage);
    }
}

fn millis(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

pub(crate) struct Stage {
    context: Context,
    name: &'static str,
    started: Instant,
    outcome: &'static str,
}

impl Stage {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            context: Context::current(),
            name,
            started: Instant::now(),
            outcome: "interrupted",
        }
    }
    pub(crate) fn result<T>(&mut self, result: &Result<T, ReadError>) {
        self.outcome = match result {
            Ok(_) => "ok",
            Err(e) => e.code(),
        };
        if result.is_err() {
            self.context.update(|s| {
                if s.error_stage.is_empty() {
                    s.error_stage = self.name;
                }
            });
        }
    }
    pub(crate) fn ok(&mut self) {
        self.outcome = "ok";
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.context.stage(
            self.name,
            if std::thread::panicking() {
                "panic"
            } else {
                self.outcome
            },
            millis(self.started),
        );
    }
}

pub(crate) async fn measure<T>(
    name: &'static str,
    future: impl Future<Output = Result<T, ReadError>>,
) -> Result<T, ReadError> {
    let mut stage = Stage::new(name);
    let result = future.await;
    stage.result(&result);
    result
}

pub(crate) fn measure_sync<T>(
    name: &'static str,
    action: impl FnOnce() -> Result<T, ReadError>,
) -> Result<T, ReadError> {
    let mut stage = Stage::new(name);
    let result = action();
    stage.result(&result);
    result
}

#[cfg(target_os = "linux")]
pub(crate) async fn node_call<T, E>(future: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    let context = Context::current();
    let started = Instant::now();
    let result = future.await;
    context.update(|s| {
        s.node_dbus_calls += 1;
        s.node_dbus_errors += u64::from(result.is_err());
        s.node_dbus_ms += millis(started);
    });
    result
}

#[cfg(target_os = "linux")]
pub(crate) fn capture_stats(nodes: usize, issues: usize, truncated: bool) {
    Context::current().update(|s| {
        s.captures += 1;
        s.nodes += nodes as u64;
        s.issues += issues as u64;
        s.truncated |= truncated;
    });
}

#[cfg(target_os = "linux")]
pub(crate) fn region_stats(nodes: usize) {
    Context::current().update(|s| {
        s.region_refreshes += 1;
        s.region_nodes += nodes as u64;
    });
}

#[cfg(target_os = "linux")]
pub(crate) fn send_click_attempted() {
    Context::current().update(|s| s.send_click_attempted = true);
}

#[cfg(target_os = "linux")]
pub(crate) fn draft_write_attempted() {
    Context::current().update(|s| s.draft_write_attempted = true);
}

pub(crate) async fn sleep(duration: Duration) {
    let mut stage = Stage::new("poll_sleep");
    let started = Instant::now();
    tokio::time::sleep(duration).await;
    stage.context.update(|s| {
        s.sleeps += 1;
        s.sleep_ms += millis(started);
    });
    stage.ok();
}

fn identifier(value: Option<&axum::http::HeaderValue>) -> String {
    value
        .and_then(|v| v.to_str().ok())
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
        .unwrap_or("")
        .to_owned()
}

struct HttpGuard {
    context: Context,
    route: String,
    method: String,
    started: Instant,
    status: u16,
}
impl Drop for HttpGuard {
    fn drop(&mut self) {
        let c = &self.context;
        tracing::debug!(target: "wechat_ui_daemon::telemetry", event="http_complete", request_id=%c.request_id,
            run_id=%c.run_id, case_id=%c.case_id, client_request_id=%c.client_request_id,
            route=%self.route, method=%self.method, http_status=self.status, http_handler_ms=millis(self.started),
            outcome=if self.status==0 { "interrupted" } else { "response_ready" });
    }
}

async fn observe(request: Request, next: Next) -> Response {
    let context = Context::new(
        identifier(request.headers().get("x-bench-run-id")),
        identifier(request.headers().get("x-bench-case-id")),
        identifier(request.headers().get("x-client-request-id")),
    );
    let mut guard = HttpGuard {
        context: context.clone(),
        route: request
            .extensions()
            .get::<MatchedPath>()
            .map_or("unmatched", MatchedPath::as_str)
            .to_owned(),
        method: request.method().to_string(),
        started: Instant::now(),
        status: 0,
    };
    context
        .scope(async {
            let mut response = next.run(request).await;
            guard.status = response.status().as_u16();
            response.headers_mut().insert(
                "x-request-id",
                context.request_id.parse().expect("generated ASCII ID"),
            );
            response
        })
        .await
}

pub(crate) fn http(router: Router) -> Router {
    router.layer(middleware::from_fn(observe))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canceled_stages_are_logged_and_request_contents_are_excluded() {
        use std::io::Write;
        use tower::ServiceExt;
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = bytes.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || Sink(writer.clone()))
            .finish();
        // 本测试进程使用全局 subscriber，避免并行测试的首次 callsite 注册与短命
        // thread-local dispatcher 交错，造成冷启动事件的测试假阴性。
        tracing::subscriber::set_global_default(subscriber).unwrap();
        {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let context = Context::new("run".into(), "case".into(), "client".into());
                    context
                        .scope(async {
                            // 先确定已经 poll 进入阶段，再丢弃 future；不依赖墙钟超时在高负载
                            // 测试机上是否早于第一次 poll 触发。
                            let mut pending =
                                Box::pin(measure::<()>("canceled_stage", std::future::pending()));
                            std::future::poll_fn(|cx| {
                                assert!(pending.as_mut().poll(cx).is_pending());
                                std::task::Poll::Ready(())
                            })
                            .await;
                            drop(pending);
                            let _ = measure_sync::<()>("failed_stage", || {
                                Err(ReadError::WindowChanged)
                            });
                        })
                        .await;
                    let app = crate::http::router(crate::ui::UiService::start(
                        crate::ui::UiConfig::default(),
                    ));
                    let request = axum::http::Request::builder()
                        .method("POST")
                        .uri("/v1/messages/send?private_query_marker")
                        .header("content-type", "application/json")
                        .header("x-bench-run-id", "private/invalid/header")
                        .body(axum::body::Body::from("private_body_marker"))
                        .unwrap();
                    let response = app.oneshot(request).await.unwrap();
                    assert_eq!(response.status(), 400);
                });
        }
        let log = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        for marker in [
            "private_query_marker",
            "private_body_marker",
            "private/invalid/header",
        ] {
            assert!(!log.contains(marker));
        }
        let events: Vec<serde_json::Value> = log
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert!(
            events
                .iter()
                .any(|e| e["fields"]["stage"] == "canceled_stage"
                    && e["fields"]["outcome"] == "interrupted")
        );
        assert!(events.iter().any(|e| e["fields"]["stage"] == "failed_stage"
            && e["fields"]["outcome"] == "login_window_changed"));
        assert!(
            events
                .iter()
                .any(|e| e["fields"]["event"] == "http_complete"
                    && e["fields"]["http_status"] == 400)
        );
    }
    #[test]
    fn correlation_ids_are_bounded_and_do_not_accept_arbitrary_text() {
        use axum::http::HeaderValue;
        assert_eq!(
            identifier(Some(&HeaderValue::from_static("run-1.alpha_2"))),
            "run-1.alpha_2"
        );
        for text in ["a b", "a/b", "", &"x".repeat(65)] {
            assert_eq!(identifier(Some(&HeaderValue::from_str(text).unwrap())), "");
        }
    }
    #[tokio::test]
    async fn context_survives_queue_style_handoff_and_blocking_threads() {
        let mut context = Context::new("run".into(), "case".into(), "client".into());
        context.enabled = true;
        context
            .scope(async {
                let transferred = Context::current();
                tokio::spawn(async move {
                    transferred
                        .scope(async {
                            let current = Context::current();
                            tokio::task::spawn_blocking(move || {
                                current.sync_scope(|| {
                                    let mut stage = Stage::new("failure");
                                    stage.result::<()>(&Err(ReadError::WindowChanged));
                                })
                            })
                            .await
                            .unwrap();
                        })
                        .await
                })
                .await
                .unwrap();
            })
            .await;
        assert_eq!(context.stats.lock().unwrap().error_stage, "failure");
    }
}
