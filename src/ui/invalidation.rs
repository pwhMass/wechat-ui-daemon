// SPDX-License-Identifier: MIT
#[cfg(target_os = "linux")]
use crate::telemetry::Context;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::watch;

#[cfg(target_os = "linux")]
mod regions;
mod trace;
pub(super) use trace::Change;
#[cfg(target_os = "linux")]
pub(super) use trace::enabled as trace_enabled;

#[derive(Clone)]
pub(super) struct WindowRevision {
    watch: Arc<Invalidation>,
    version: u64,
}

impl WindowRevision {
    pub(super) fn report(&self, bus_closed: Option<bool>) -> crate::telemetry::WindowGuardReport {
        let last = *self
            .watch
            .last_window_change
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::telemetry::WindowGuardReport {
            captured_version: self.version,
            current_version: self.watch.window_version(),
            events_healthy: self.watch.events_healthy.load(Ordering::Acquire),
            geometry_healthy: self.watch.geometry_healthy.load(Ordering::Acquire),
            bus_closed,
            cause: last.map_or("none", |c| c.cause),
            cause_version: last.map_or(0, |c| c.version),
            changed_window: last.and_then(|c| c.window),
            client_window: self.watch.client_window.load(Ordering::Acquire) as u32,
            top_window: self.watch.top_window.load(Ordering::Acquire) as u32,
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn trace_rejected(&self, stage: &'static str, bus_closed: Option<bool>) {
        Context::current().window_guard_rejected(stage, &self.report(bus_closed));
    }
    // 首次介绍出现时可能有两个 frame，尚不能建立单主窗口的几何监听。
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn topology_is_current(&self) -> bool {
        self.watch.events_healthy.load(Ordering::Acquire)
            && self.watch.window_version() == self.version
    }
    pub(super) fn is_current(&self) -> bool {
        self.watch.healthy() && self.watch.window_version() == self.version
    }

    pub(super) fn belongs_to(&self, watch: &Arc<Invalidation>) -> bool {
        Arc::ptr_eq(&self.watch, watch)
    }
}

pub(super) struct EditorTextChange {
    pub(super) sender: String,
    pub(super) path: String,
    pub(super) offset: i32,
    pub(super) length: i32,
    pub(super) received_at: Instant,
}

#[cfg(target_os = "linux")]
struct DeleteProbe {
    context: Context,
    sender: String,
    path: String,
    pressed_at: Arc<OnceLock<Instant>>,
    text_utf16: usize,
}

#[cfg(target_os = "linux")]
pub(super) struct DeleteTraceGuard(Arc<Invalidation>);

#[cfg(target_os = "linux")]
impl Drop for DeleteTraceGuard {
    fn drop(&mut self) {
        self.0
            .delete_probe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

impl EditorTextChange {
    pub(super) fn inserts_media(&self, sender: &str, path: &str, pasted_at: Instant) -> bool {
        self.matches_editor_after_press(sender, path, pasted_at)
            && self.offset == 0
            && self.length == 1
    }
    fn matches_editor_after_press(&self, sender: &str, path: &str, pressed_at: Instant) -> bool {
        self.sender == sender && self.path == path && self.received_at >= pressed_at
    }

    pub(super) fn clears(
        &self,
        sender: &str,
        path: &str,
        pressed_at: Instant,
        text_utf16: usize,
    ) -> bool {
        // 实测微信在发送后把文档结尾的一个单元也计入删除长度。
        let Some(length) = text_utf16.checked_add(1) else {
            return false;
        };
        self.matches_editor_after_press(sender, path, pressed_at)
            && self.offset == 0
            && usize::try_from(self.length).ok() == Some(length)
    }
}

/// 通知只使索引失效，不直接拼接正文补丁。generation 在读前/读后比较，避免刷新期间
/// 收到的通知被一次“清脏”覆盖。所有原子字段仅控制缓存，不能代替实际 UI 核对。
#[derive(Default)]
pub(super) struct Invalidation {
    pub(super) login: Arc<super::auth::LoginSession>,
    #[cfg(target_os = "linux")]
    pub(super) startup: Option<Arc<super::startup::Startup>>,
    /// Message-body revision. Window changes also invalidate bodies, editor changes do not.
    version: AtomicU64,
    trace: trace::TraceState,
    #[cfg(target_os = "linux")]
    regions: regions::Regions,
    window_version: AtomicU64,
    last_window_change: Mutex<Option<WindowChange>>,
    client_window: AtomicU64,
    top_window: AtomicU64,
    send_updates: watch::Sender<Option<EditorTextChange>>,
    media_updates: watch::Sender<Option<EditorTextChange>>,
    // A coalesced wake-up only; no event is interpreted as search completion.
    #[cfg(target_os = "linux")]
    search_updates: watch::Sender<()>,
    #[cfg(target_os = "linux")]
    delete_probe: Mutex<Option<DeleteProbe>>,
    pub(super) events_healthy: AtomicBool,
    pub(super) geometry_healthy: AtomicBool,
}

#[derive(Clone, Copy)]
struct WindowChange {
    version: u64,
    cause: &'static str,
    window: Option<u32>,
}

impl Invalidation {
    #[cfg(target_os = "linux")]
    pub(super) fn subscribe_search_updates(&self) -> watch::Receiver<()> {
        self.search_updates.subscribe()
    }
    #[cfg(target_os = "linux")]
    pub(super) fn has_search_waiters(&self) -> bool {
        self.search_updates.receiver_count() != 0
    }
    #[cfg(target_os = "linux")]
    pub(super) fn notify_search_update(&self) {
        self.search_updates.send_replace(());
    }
    pub(super) fn window_watch_started(&self, client: u32, top: u32) {
        self.client_window
            .store(u64::from(client), Ordering::Release);
        self.top_window.store(u64::from(top), Ordering::Release);
    }
    #[cfg(target_os = "linux")]
    pub(super) fn with_startup(
        startup: Option<Arc<super::startup::Startup>>,
        login: Arc<super::auth::LoginSession>,
    ) -> Self {
        Self {
            startup,
            login,
            ..Self::default()
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn subscribe_media_updates(
        &self,
    ) -> Option<watch::Receiver<Option<EditorTextChange>>> {
        self.events_healthy
            .load(Ordering::Acquire)
            .then(|| self.media_updates.subscribe())
    }
    #[cfg(target_os = "linux")]
    pub(super) fn has_media_waiters(&self) -> bool {
        self.media_updates.receiver_count() != 0
    }
    #[cfg(target_os = "linux")]
    pub(super) fn notify_media_insert(&self, change: EditorTextChange) {
        self.media_updates.send_replace(Some(change));
    }
    pub(super) fn changed(&self) {
        self.changed_by(Change {
            source: "command",
            signal: "unspecified",
            ..Change::default()
        });
    }
    pub(super) fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
    #[cfg(test)]
    pub(super) fn window_changed(&self) {
        self.window_changed_because("unspecified", None);
    }
    pub(super) fn window_changed_because(&self, cause: &'static str, window: Option<u32>) {
        self.window_changed_from(
            cause,
            window,
            Change {
                source: "window",
                signal: cause,
                window,
                ..Default::default()
            },
        );
    }
    pub(super) fn window_changed_from(
        &self,
        cause: &'static str,
        window: Option<u32>,
        change: Change<'_>,
    ) {
        let version = self.window_version.fetch_add(1, Ordering::AcqRel) + 1;
        *self
            .last_window_change
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(WindowChange {
            version,
            cause,
            window,
        });
        self.changed_by(change);
    }
    pub(super) fn window_version(&self) -> u64 {
        self.window_version.load(Ordering::Acquire)
    }
    pub(super) fn window_revision(self: &Arc<Self>) -> WindowRevision {
        WindowRevision {
            watch: self.clone(),
            version: self.window_version(),
        }
    }
    pub(super) fn healthy(&self) -> bool {
        self.events_healthy.load(Ordering::Acquire) && self.geometry_healthy.load(Ordering::Acquire)
    }
    pub(super) fn subscribe_send_updates(
        &self,
    ) -> Option<watch::Receiver<Option<EditorTextChange>>> {
        self.events_healthy
            .load(Ordering::Acquire)
            .then(|| self.send_updates.subscribe())
    }
    pub(super) fn notify_send_update(&self, deletion: EditorTextChange) {
        #[cfg(target_os = "linux")]
        let trace = if tracing::enabled!(target: "wechat_ui_daemon::telemetry", tracing::Level::DEBUG)
        {
            let probe = self.delete_probe.lock().unwrap_or_else(|e| e.into_inner());
            probe.as_ref().and_then(|probe| {
                let pressed_at = *probe.pressed_at.get()?;
                if !deletion.matches_editor_after_press(&probe.sender, &probe.path, pressed_at) {
                    return None;
                }
                let expected =
                    deletion.clears(&probe.sender, &probe.path, pressed_at, probe.text_utf16);
                Some((
                    probe.context.clone(),
                    pressed_at,
                    deletion.received_at,
                    deletion.offset,
                    deletion.length,
                    expected,
                ))
            })
        } else {
            None
        };
        self.send_updates.send_replace(Some(deletion));
        #[cfg(target_os = "linux")]
        if let Some((context, pressed_at, received_at, offset, length, expected)) = trace {
            context.editor_delete(pressed_at, received_at, offset, length, expected);
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn trace_deletions(
        self: &Arc<Self>,
        sender: &str,
        path: &str,
        pressed_at: Arc<OnceLock<Instant>>,
        text_utf16: usize,
    ) -> Option<DeleteTraceGuard> {
        let context = Context::current();
        if !context.is_enabled() {
            return None;
        }
        // 串行 worker 在点击前登记，事件监听线程只读取这次发送的观测上下文。
        self.delete_probe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(DeleteProbe {
                context,
                sender: sender.to_owned(),
                path: path.to_owned(),
                pressed_at,
                text_utf16,
            });
        Some(DeleteTraceGuard(self.clone()))
    }
    pub(super) fn has_send_waiters(&self) -> bool {
        self.send_updates.receiver_count() != 0
    }
    pub(super) fn event_waiters_stopped(&self) {
        self.send_updates.send_replace(None);
        self.media_updates.send_replace(None);
    }
    #[cfg(target_os = "linux")]
    pub(super) fn login_hint(&self) {
        self.login.hint();
        self.event_waiters_stopped();
    }
    pub(super) fn event_lost(&self) {
        self.login.hint();
        self.events_healthy.store(false, Ordering::Release);
        self.changed_by(Change {
            source: "listener",
            signal: "atspi_stream_lost",
            ..Change::default()
        });
        self.event_waiters_stopped();
    }
    pub(super) fn geometry_lost(&self) {
        self.geometry_healthy.store(false, Ordering::Release);
        self.window_changed_because("geometry_listener_lost", None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn rejection_report_distinguishes_revision_bus_and_listener_failures() {
        let state = Arc::new(Invalidation::default());
        state.window_watch_started(11, 12);
        state.events_healthy.store(true, Ordering::Release);
        state.geometry_healthy.store(true, Ordering::Release);
        let revision = state.window_revision();
        state.window_changed_because("x11.map", Some(13));
        let report = revision.report(Some(false));
        assert_eq!((report.captured_version, report.current_version), (0, 1));
        assert_eq!((report.cause, report.cause_version), ("x11.map", 1));
        assert_eq!(report.changed_window, Some(13));
        assert_eq!((report.client_window, report.top_window), (11, 12));
        assert!(report.events_healthy && report.geometry_healthy);
        assert_eq!(report.bus_closed, Some(false));
        state.event_lost();
        let report = revision.report(Some(true));
        assert!(!report.events_healthy && report.geometry_healthy);
        assert_eq!(report.bus_closed, Some(true));
        state.geometry_lost();
        let report = revision.report(None);
        assert!(!report.geometry_healthy);
        assert_eq!(report.cause, "geometry_listener_lost");
        assert_eq!(report.cause_version, report.current_version);
    }

    #[test]
    fn full_delete_event_requires_the_expected_editor_range_and_click() {
        let pressed_at = Instant::now();
        let mut deletion = EditorTextChange {
            sender: ":1.5".into(),
            path: "/editor".into(),
            offset: 0,
            length: 5,
            received_at: pressed_at,
        };
        let units = "测试🙂".encode_utf16().count();
        assert!(deletion.clears(":1.5", "/editor", pressed_at, units));
        assert!(!deletion.clears(":1.6", "/editor", pressed_at, units));
        assert!(!deletion.clears(":1.5", "/search", pressed_at, units));
        assert!(!deletion.clears(":1.5", "/editor", pressed_at, units + 1));
        let insertion = EditorTextChange {
            sender: ":1.5".into(),
            path: "/editor".into(),
            offset: 0,
            length: 1,
            received_at: pressed_at,
        };
        assert!(insertion.inserts_media(":1.5", "/editor", pressed_at));
        assert!(!insertion.inserts_media(":1.5", "/search", pressed_at));
        assert!(!insertion.inserts_media(":1.5", "/editor", pressed_at + Duration::from_millis(1)));
        deletion.offset = 1;
        assert!(!deletion.clears(":1.5", "/editor", pressed_at, units));
        deletion.offset = 0;
        assert!(!deletion.clears(
            ":1.5",
            "/editor",
            pressed_at + Duration::from_millis(1),
            units
        ));
        deletion.received_at = pressed_at + Duration::from_millis(35);
        deletion.length = 2;
        assert!(deletion.matches_editor_after_press(":1.5", "/editor", pressed_at));
        assert!(!deletion.clears(":1.5", "/editor", pressed_at, units));
    }

    #[tokio::test]
    async fn stream_loss_clears_the_pending_deletion_and_closes_admission() {
        let state = Invalidation::default();
        assert!(state.subscribe_send_updates().is_none());
        state.events_healthy.store(true, Ordering::Release);
        let mut updates = state.subscribe_send_updates().unwrap();
        assert!(state.has_send_waiters());
        state.notify_send_update(EditorTextChange {
            sender: ":1.5".into(),
            path: "/editor".into(),
            offset: 0,
            length: 5,
            received_at: Instant::now(),
        });
        assert!(updates.borrow().is_some());
        state.event_lost();
        updates.changed().await.unwrap();
        assert!(updates.borrow().is_none());
        assert!(state.subscribe_send_updates().is_none());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn login_loss_revokes_editor_events_even_when_the_sender_and_path_are_reused() {
        use crate::login::LoginState;
        let state = Invalidation::default();
        state.login.observe(LoginState::LoggedIn, 0);
        state.events_healthy.store(true, Ordering::Release);
        state.bind_editor(":1.5", "/editor");
        state.bind_regions(vec![((":1.5".into(), "/row".into()), "message_row")]);
        let old = state.login.lease();
        let mut sends = state.subscribe_send_updates().unwrap();
        let mut media = state.subscribe_media_updates().unwrap();
        state.notify_send_update(EditorTextChange {
            sender: ":1.5".into(),
            path: "/editor".into(),
            offset: 0,
            length: 2,
            received_at: Instant::now(),
        });
        state.login_hint();
        sends.changed().await.unwrap();
        media.changed().await.unwrap();
        assert!(sends.borrow().is_none());
        assert!(media.borrow().is_none());
        state
            .login
            .observe(LoginState::LoginRequired, state.login.revision());
        state.clear_bindings();
        assert!(!state.is_editor(":1.5", "/editor"));
        assert_eq!(state.event_region(":1.5", "/row"), "unknown");
        state
            .login
            .observe(LoginState::LoggedIn, state.login.revision());
        state.bind_editor(":1.5", "/editor");
        assert_eq!(
            old.check(),
            Err(crate::error::ReadError::LoginSessionChanged)
        );
        assert!(state.login.lease().check().is_ok());
    }

    #[test]
    fn intro_guard_requires_window_events_but_not_a_single_frame_geometry_watch() {
        let state = Arc::new(Invalidation::default());
        state.events_healthy.store(true, Ordering::Release);
        let revision = state.window_revision();
        assert!(revision.topology_is_current());
        assert!(!revision.is_current());
        state.changed();
        assert!(revision.topology_is_current());
        state.window_changed();
        assert!(!revision.topology_is_current());
        let revision = state.window_revision();
        state.event_lost();
        assert!(!revision.topology_is_current());
    }

    #[test]
    fn notification_during_refresh_and_stream_loss_invalidate_old_revision() {
        let s = Arc::new(Invalidation::default());
        s.events_healthy.store(true, Ordering::Release);
        s.geometry_healthy.store(true, Ordering::Release);
        let before = s.version();
        let window = s.window_version();
        let revision = s.window_revision();
        s.changed();
        assert_ne!(before, s.version());
        assert_eq!(window, s.window_version());
        assert!(revision.belongs_to(&s) && revision.is_current());
        s.window_changed();
        assert_ne!(window, s.window_version());
        assert!(!revision.is_current());
        assert!(s.healthy());
        let before = s.version();
        s.event_lost();
        assert!(!s.healthy());
        assert_ne!(before, s.version());
        s.events_healthy.store(true, Ordering::Release);
        assert!(s.healthy());
        s.geometry_lost();
        assert!(!s.healthy());
    }
}
