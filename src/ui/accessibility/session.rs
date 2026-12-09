// SPDX-License-Identifier: MIT
use super::capture::{Captured, Scope};
use crate::{
    error::ReadError,
    model::{UiObservation, UiSnapshot},
    telemetry,
    ui::{
        Target, UiConfig,
        invalidation::{DeleteTraceGuard, EditorTextChange, Invalidation},
        x11,
    },
    wechat,
};
use atspi::{
    ObjectRefOwned,
    zbus::{Connection, fdo::DBusProxy},
};
use std::{
    sync::{Arc, OnceLock, atomic::Ordering},
    time::{Duration, Instant},
};

mod checkpoints;
mod conversation_access;
mod draft_access;
mod events;
mod intro_access;
mod messages;
mod search_access;
mod send_access;
mod status;
mod title;

pub(in crate::ui) use checkpoints::CheckedWindow;
pub(in crate::ui) use draft_access::DraftAccess;
pub(in crate::ui) use search_access::SearchAccess;
pub(in crate::ui) use send_access::{SendAccess, SendEditor};

#[cfg(test)]
use messages::cache_usable;
use messages::{MAX_STRUCTURE_AGE, MessageRegion};

struct Connected {
    bus: Connection,
    root: ObjectRefOwned,
    invalidation: Arc<Invalidation>,
    _events: Option<events::EventWatch>,
    geometry: Option<x11::GeometryWatch>,
    discovered: bool,
    opened: Instant,
}

/// 一个 worker 只持有一个 Session。稳定读取只检查四个关键节点，并复用消息行；
/// 草稿另持定位索引，但空草稿判断、写入和回读都直接查询输入框。
pub(in crate::ui) struct Session {
    startup: Option<Arc<crate::ui::startup::Startup>>,
    config: UiConfig,
    connected: Option<Connected>,
    messages: MessageRegion,
    write_index: Option<super::capture::Captured>,
    generation: u64,
    revision: u64,
    status: status::StatusRegion,
    login: Arc<crate::ui::auth::LoginSession>,
    search: search_access::SearchRegion,
}

impl Session {
    fn observe_login(&mut self, state: crate::login::LoginState, revision: u64) {
        if self.login.observe(state, revision) {
            self.status.clear();
            self.messages.clear();
            self.write_index = None;
            self.search = search_access::SearchRegion::default();
            if let Some(c) = &self.connected {
                c.invalidation.clear_bindings();
                c.invalidation.event_waiters_stopped();
            }
            tracing::info!(
                generation = self.login.generation(),
                ?state,
                "login session boundary observed"
            );
        }
    }
    pub(in crate::ui) async fn refresh_login(&mut self) -> Result<(), ReadError> {
        if self.login.needs_check() {
            self.login_status().await?;
        }
        Ok(())
    }

    pub(in crate::ui) fn bound_config(&self) -> UiConfig {
        self.config.clone()
    }
    #[cfg(test)]
    pub(in crate::ui) fn new(config: UiConfig) -> Self {
        Self::with_login(config, Arc::default())
    }
    pub(in crate::ui) fn with_login(
        config: UiConfig,
        login: Arc<crate::ui::auth::LoginSession>,
    ) -> Self {
        Self {
            login,
            startup: None,
            config,
            connected: None,
            messages: MessageRegion::default(),
            write_index: None,
            generation: 0,
            revision: 0,
            status: status::StatusRegion::default(),
            search: search_access::SearchRegion::default(),
        }
    }

    pub(in crate::ui) fn enable_startup(&mut self, signal: Arc<crate::ui::startup::Startup>) {
        self.startup = Some(signal);
    }

    pub(in crate::ui) fn invalidate(&mut self) {
        self.search.confirmed_target = None;
        self.write_index = None;
        self.invalidate_messages();
    }

    pub(in crate::ui) fn invalidate_messages(&mut self) {
        // 定位引用独立保留；切会话或发送点击会使正文失效。空草稿结论始终不跨命令复用。
        self.messages.clear();
        if let Some(c) = &self.connected {
            c.invalidation.changed_by(crate::ui::invalidation::Change {
                source: "command",
                signal: "invalidate_messages",
                ..Default::default()
            });
        }
    }

    async fn ensure(&mut self) -> Result<(), ReadError> {
        let pid = self.config.find_process()?;
        // 诊断库入口也绑定 starttime；重连不会偷偷改绑到复用同一 PID 的新进程。
        if self.config.process_start_time.is_none() {
            self.config.pid = Some(pid);
            self.config.process_start_time = Some(
                crate::linux_process::start_time(pid).map_err(|_| ReadError::ProcessNotFound)?,
            );
        }
        if let Some(c) = &self.connected {
            let owner_ok = if c.bus.is_closed() {
                false
            } else {
                let proxy = DBusProxy::new(&c.bus)
                    .await
                    .map_err(|_| ReadError::AccessibilityUnavailable)?;
                super::connection::owner_pid(&proxy, &c.root).await == Some(pid)
            };
            if !owner_ok
                || (!c.invalidation.healthy() && c.opened.elapsed() > Duration::from_secs(1))
            {
                self.login.hint();
                c.invalidation.event_waiters_stopped();
                self.status.clear();
                self.search = search_access::SearchRegion::default();
                self.connected = None;
                self.messages.clear();
                self.write_index = None;
            }
        }
        if self.connected.is_none() {
            let (bus, root, _) = super::connection::connect_root(&self.config).await?;
            let invalidation = Arc::new(Invalidation::with_startup(
                self.startup.clone(),
                self.login.clone(),
            ));
            let events = events::EventWatch::start(&bus, &root, invalidation.clone())
                .await
                .ok();
            self.generation += 1;
            self.connected = Some(Connected {
                bus,
                root,
                invalidation,
                _events: events,
                geometry: None,
                discovered: false,
                opened: Instant::now(),
            });
            if let Some(signal) = &self.startup {
                signal.request();
            }
        }
        Ok(())
    }

    async fn capture_bound(&self, scope: Scope) -> Result<Captured, ReadError> {
        let c = self.connected.as_ref().unwrap();
        super::capture::capture_on(&c.bus, &c.root, self.config.pid.unwrap(), scope).await
    }

    pub(in crate::ui) async fn full(&mut self) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        self.capture_connected(Scope::Full, "explicit_snapshot")
            .await
    }

    pub(in crate::ui) async fn login_status(
        &mut self,
    ) -> Result<crate::login::LoginStatus, ReadError> {
        self.ensure().await?;
        let login_before = self.login.revision();
        if let Some(status) = self.status.checked().await {
            self.observe_login(status.state, login_before);
            return Ok(status);
        }
        let snapshot = self
            .capture_connected(Scope::Navigation, "status_unverified")
            .await?;
        Ok(crate::login::status(&snapshot))
    }

    pub(in crate::ui) async fn messages(&mut self) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        self.capture_connected(Scope::Messages, "explicit_message_capture")
            .await
    }

    pub(in crate::ui) async fn controls(
        &mut self,
        reason: &'static str,
    ) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        self.capture_connected(Scope::Navigation, reason).await
    }

    pub(in crate::ui) async fn navigation(&mut self) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        self.refresh_or_capture(Scope::Navigation, "navigate", 100)
            .await
    }

    pub(in crate::ui) async fn search_access(&mut self) -> Result<SearchAccess, ReadError> {
        self.ensure().await?;
        if self.write_index.is_none() {
            self.capture_connected(Scope::Navigation, "search_locator_missing")
                .await?;
        }
        SearchAccess::new(
            self.write_index
                .as_ref()
                .ok_or(ReadError::IncompleteSnapshot)?,
            &self.connected.as_ref().unwrap().invalidation,
        )
    }

    pub(in crate::ui) fn search_finished(&mut self, target: Option<wechat::ConversationTarget>) {
        self.search.confirmed_target = target;
    }

    async fn capture_connected(
        &mut self,
        scope: Scope,
        reason: &'static str,
    ) -> Result<UiSnapshot, ReadError> {
        // 完整重同步失败后不能重新启用之前的索引。
        self.status.clear();
        self.messages.clear();
        self.write_index = None;
        let start = Instant::now();
        // 采集前后的版本来自同一连接。这里不再重新发现应用或更换监听器。
        let c = self.connected.as_ref().unwrap();
        let before = c.invalidation.version();
        let login_before = self.login.revision();
        let reason = if c.discovered {
            reason
        } else if self.generation == 1 {
            "first_discovery"
        } else {
            "connection_rebuilt"
        };
        let mode = if scope == Scope::Navigation {
            "control_capture"
        } else {
            "full_capture"
        };
        telemetry::Context::current().capture_path(mode, reason);
        let captured = self.capture_bound(scope).await?;
        let c = self.connected.as_mut().unwrap();
        if c.geometry.is_none() {
            let frames: Vec<_> = captured
                .snapshot
                .nodes
                .iter()
                .filter(|n| n.role == "frame")
                .collect();
            if let [frame] = frames.as_slice()
                && let Some(bounds) = frame.bounds
            {
                let target = Target {
                    frame: bounds,
                    frame_name: frame.name.clone(),
                    bounds,
                    name: frame.name.clone(),
                };
                c.geometry =
                    x11::GeometryWatch::start(self.config.clone(), target, c.invalidation.clone())
                        .await
                        .ok();
            }
        }
        Ok(self.record_capture(captured, scope, mode, before, login_before, start))
    }

    async fn refresh_or_capture(
        &mut self,
        scope: Scope,
        reason: &'static str,
        limit: usize,
    ) -> Result<UiSnapshot, ReadError> {
        let c = self.connected.as_ref().unwrap();
        let started = Instant::now();
        let before = c.invalidation.version();
        let login_before = self.login.revision();
        let fallback_reason = if let Some(seed) = &self.write_index
            && c.invalidation.healthy()
        {
            let mode = if scope == Scope::Messages {
                "regional_capture"
            } else {
                "navigation"
            };
            telemetry::Context::current().capture_path(mode, reason);
            // A bounded region refresh still nests several D-Bus futures; avoid multiplying
            // their inline size across navigation, reads and send preparation.
            match Box::pin(conversation_access::refresh(seed, scope, limit)).await {
                Ok(captured)
                    if c.invalidation.healthy()
                        && wechat::current_conversation(&captured.snapshot).is_ok() =>
                {
                    return Ok(self.record_capture(
                        captured,
                        scope,
                        mode,
                        before,
                        login_before,
                        started,
                    ));
                }
                // 标题与输入框尚在更新时，保留原定位，交给导航的下一轮观察。
                Err(ReadError::ConversationNotOpened) if scope == Scope::Navigation => {
                    return Err(ReadError::ConversationNotOpened);
                }
                Ok(_) => "region_unverified",
                Err(error) => error.code(),
            }
        } else if c.invalidation.healthy() {
            "locator_missing"
        } else {
            "listener_unhealthy"
        };
        self.capture_connected(scope, fallback_reason).await
    }

    fn record_capture(
        &mut self,
        captured: Captured,
        scope: Scope,
        mode: &'static str,
        before: u64,
        login_before: u64,
        started: Instant,
    ) -> UiSnapshot {
        let login = crate::login::status(&captured.snapshot).state;
        self.observe_login(login, login_before);
        let c = self.connected.as_mut().unwrap();
        let mut output = captured.snapshot.clone();
        let complete = !output.truncated && output.issues.is_empty();
        if complete && login == crate::login::LoginState::LoggedIn && !self.login.needs_check() {
            self.status
                .remember(&captured, c.invalidation.window_revision());
            if let Ok(chat) = wechat::current_conversation(&captured.snapshot) {
                let reference = &captured.objects[chat.editor.id];
                if let Some(sender) = reference.name_as_str() {
                    c.invalidation.bind_editor(sender, reference.path_as_str());
                }
            }
            // Region membership is part of cache policy even when TRACE is off.
            c.invalidation
                .bind_regions(events::source_regions(&captured));
            c.discovered = true;
            self.write_index = Some(captured.clone());
        }
        // 只有含正文的快照可以回给后续读请求，期间收到通知的快照也不参加复用。
        if scope == Scope::Messages {
            if crate::ui::invalidation::trace_enabled() {
                telemetry::Context::current().message_cache_revision(
                    c.invalidation.trace_id(),
                    "capture",
                    Some(before),
                    c.invalidation.version(),
                );
            }
            if complete
                && login == crate::login::LoginState::LoggedIn
                && !self.login.needs_check()
                && before == c.invalidation.version()
            {
                self.messages.record(captured, before, started);
            } else {
                self.messages.clear();
            }
        }
        self.annotate(&mut output, mode, started);
        output
    }

    fn annotate(&mut self, snapshot: &mut UiSnapshot, mode: &str, built: Instant) {
        self.revision += 1;
        let c = self.connected.as_ref().unwrap();
        snapshot.observation = Some(UiObservation {
            instance_generation: self.generation,
            revision: self.revision,
            mode: mode.into(),
            structure_captured_at_unix_ms: self
                .messages
                .structure_at()
                .unwrap_or(snapshot.captured_at_unix_ms),
            structure_age_ms: built.elapsed().as_millis() as u64,
            structure_max_age_ms: MAX_STRUCTURE_AGE.as_millis() as u64,
            event_watch_healthy: c.invalidation.events_healthy.load(Ordering::Acquire),
            geometry_watch_healthy: c.invalidation.geometry_healthy.load(Ordering::Acquire),
        });
    }

    pub(in crate::ui) async fn read(&mut self, limit: usize) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        let c = self.connected.as_ref().unwrap();
        match self.messages.reuse(limit, &c.invalidation).await {
            Ok((mut snapshot, built)) => {
                self.annotate(&mut snapshot, "checked_cache", built);
                Ok(snapshot)
            }
            Err(reason) => {
                self.messages.clear();
                self.refresh_or_capture(Scope::Messages, reason, limit)
                    .await
            }
        }
    }

    /// File Transfer has an unambiguous built-in target. Named reads use search
    /// to check current local result ambiguity before opening a conversation.
    pub(in crate::ui) async fn read_if_current(
        &mut self,
        target: &wechat::ConversationTarget,
        limit: usize,
    ) -> Result<Option<UiSnapshot>, ReadError> {
        if !matches!(target, wechat::ConversationTarget::FileTransfer {}) {
            return Ok(None);
        }
        let current_matches = self
            .write_index
            .as_ref()
            .and_then(|c| wechat::current_conversation(&c.snapshot).ok())
            .is_some_and(|chat| wechat::navigation::matches_title(target, &chat.editor.name));
        if !current_matches {
            return Ok(None);
        }
        let snapshot = self.read(limit).await?;
        // read() validates the live editor; a reused object can now belong to another chat.
        if wechat::current_conversation(&snapshot)
            .is_ok_and(|chat| wechat::navigation::matches_title(target, &chat.editor.name))
        {
            Ok(Some(snapshot))
        } else {
            Ok(None)
        }
    }

    pub(in crate::ui) async fn set_draft(
        &mut self,
        requested: &wechat::ConversationTarget,
        expected: &crate::draft::Editor,
        text: &str,
    ) -> Result<(), ReadError> {
        self.invalidate();
        let captured = tokio::time::timeout(Duration::from_secs(15), async {
            self.ensure().await?;
            telemetry::Context::current().capture_path("full_capture", "draft_diagnostic");
            self.capture_bound(Scope::Full).await
        })
        .await
        .map_err(|_| ReadError::CaptureTimedOut)??;
        super::draft::set_draft(captured, &self.config, requested, expected, text).await
    }

    pub(in crate::ui) async fn draft_target(
        &mut self,
        requested: &wechat::ConversationTarget,
    ) -> Result<Option<DraftAccess>, ReadError> {
        self.refresh_login().await?;
        self.ensure().await?;
        // A matching editor title alone does not establish named-target uniqueness.
        // After one successful search, serial commands may reuse that binding;
        // DraftAccess still reads the live editor name before writing.
        if self.search.requires_search(requested) {
            return Ok(None);
        }
        let c = self.connected.as_ref().unwrap();
        // 写入定位不按年龄过期。打开访问上下文时会重新核对窗口、会话和编辑框。
        if let Some(captured) = &self.write_index
            && c.invalidation.healthy()
            && let Ok(access) = DraftAccess::open(
                captured.clone(),
                self.config.clone(),
                requested,
                c.invalidation.clone(),
                c.geometry.as_ref(),
            )
            .await
        {
            return Ok(access);
        }
        self.refresh_or_capture(Scope::Navigation, "draft_locator_recheck", 100)
            .await?;
        let captured = match &self.write_index {
            Some(captured) => captured.clone(),
            None => return Err(ReadError::IncompleteSnapshot),
        };
        let c = self.connected.as_ref().unwrap();
        DraftAccess::open(
            captured,
            self.config.clone(),
            requested,
            c.invalidation.clone(),
            c.geometry.as_ref(),
        )
        .await
    }

    pub(in crate::ui) fn target_requires_search(
        &self,
        target: &wechat::ConversationTarget,
    ) -> bool {
        self.search.requires_search(target)
    }

    pub(in crate::ui) async fn send_access(&mut self) -> Result<SendAccess, ReadError> {
        self.refresh_login().await?;
        self.ensure().await?;
        if let Ok(access) = self.current_send_access() {
            return Ok(access);
        }
        self.capture_connected(Scope::Navigation, "send_locator_recheck")
            .await?;
        self.current_send_access()
    }

    pub(in crate::ui) fn send_updates(
        &self,
    ) -> Option<tokio::sync::watch::Receiver<Option<EditorTextChange>>> {
        self.connected
            .as_ref()?
            .invalidation
            .subscribe_send_updates()
    }

    pub(in crate::ui) fn trace_send_deletions(
        &self,
        editor: &SendEditor,
        pressed_at: Arc<OnceLock<Instant>>,
        text_utf16: usize,
    ) -> Option<DeleteTraceGuard> {
        editor.trace_deletions(
            &self.connected.as_ref()?.invalidation,
            pressed_at,
            text_utf16,
        )
    }

    pub(in crate::ui) fn current_send_editor(
        &self,
        editor: &crate::draft::Editor,
    ) -> Result<SendEditor, ReadError> {
        let index = self
            .write_index
            .as_ref()
            .ok_or(ReadError::SendControlUnavailable)?;
        SendEditor::new(index, &self.config, editor, self.login.lease())
    }

    pub(in crate::ui) fn current_send_access(&self) -> Result<SendAccess, ReadError> {
        let index = self
            .write_index
            .as_ref()
            .ok_or(ReadError::IncompleteSnapshot)?;
        let connected = self
            .connected
            .as_ref()
            .ok_or(ReadError::AccessibilityUnavailable)?;
        if !connected.invalidation.healthy() {
            return Err(ReadError::IncompleteSnapshot);
        }
        SendAccess::new(
            index.clone(),
            self.config.clone(),
            connected.invalidation.clone(),
        )
    }

    pub(in crate::ui) async fn shutdown(&mut self) {
        self.search = search_access::SearchRegion::default();
        self.status.clear();
        self.messages.clear();
        self.write_index = None;
        if let Some(mut c) = self.connected.take()
            && let Some(events) = c._events.take()
        {
            events.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmed_login_boundaries_discard_the_previous_search_binding() {
        use crate::login::LoginState;
        let mut session = Session::new(UiConfig::default());
        session.observe_login(LoginState::LoggedIn, 0);
        let target = wechat::ConversationTarget::Name {
            name: "test".into(),
            chat_type: None,
        };
        session.search_finished(Some(target.clone()));
        let generation = session.login.generation();
        session.observe_login(LoginState::Unknown, 0);
        assert!(!session.target_requires_search(&target));
        session.observe_login(LoginState::LoginRequired, 0);
        assert!(session.target_requires_search(&target));
        assert_ne!(session.login.generation(), generation);
        session.observe_login(LoginState::LoggedIn, 0);
        assert!(session.target_requires_search(&target));
        assert!(session.write_index.is_none());
    }

    #[test]
    fn revision_ttl_and_listener_health_all_gate_reuse() {
        assert!(cache_usable(Duration::from_millis(1), 1, 1, true));
        assert!(!cache_usable(MAX_STRUCTURE_AGE, 1, 1, true));
        assert!(!cache_usable(Duration::ZERO, 1, 2, true));
        assert!(!cache_usable(Duration::ZERO, 1, 1, false));
    }

    #[test]
    fn notification_after_initial_check_invalidates_the_cached_revision() {
        let state = Invalidation::default();
        state.events_healthy.store(true, Ordering::Release);
        state.geometry_healthy.store(true, Ordering::Release);
        let captured = state.version();
        assert!(cache_usable(
            Duration::ZERO,
            captured,
            state.version(),
            state.healthy()
        ));

        state.changed();

        assert!(!cache_usable(
            Duration::ZERO,
            captured,
            state.version(),
            state.healthy()
        ));
    }
    #[tokio::test]
    #[ignore = "manual same-user live WeChat query-only lifecycle acceptance"]
    async fn live_state_reconnect() {
        let mut session = Session::new(UiConfig::from_env().unwrap());
        session.full().await.unwrap();
        let first = session.read(100).await.unwrap();
        let baseline = wechat::read_current(&first, 100).unwrap();
        assert!(
            baseline.chat == "文件传输助手",
            "open File Transfer before acceptance"
        );
        let observation = first.observation.as_ref().unwrap();
        assert!(
            observation.event_watch_healthy && observation.geometry_watch_healthy,
            "live watchers unavailable"
        );
        let first_generation = session.generation;
        assert!(session.write_index.is_some());
        session.invalidate_messages();
        assert!(session.messages.is_empty());
        assert!(session.write_index.is_some());
        let first_revision = session.revision;
        tokio::time::sleep(MAX_STRUCTURE_AGE + Duration::from_millis(100)).await;
        // 超过消息缓存的有效期后，草稿与发送仍应使用原索引。此处仅取得访问上下文。
        assert!(
            session
                .draft_target(&wechat::ConversationTarget::FileTransfer {})
                .await
                .unwrap()
                .is_some()
        );
        assert!(session.current_send_access().is_ok());
        assert_eq!(session.revision, first_revision, "write index was rebuilt");
        let navigation = session.navigation().await.unwrap();
        let list = wechat::current_conversation(&navigation).unwrap().list;
        assert_eq!(navigation.observation.as_ref().unwrap().mode, "navigation");
        assert!(
            !navigation
                .nodes
                .iter()
                .any(|node| node.parent == Some(list.id))
        );
        assert!(session.messages.is_empty());
        let after_navigation = session.read(100).await.unwrap();
        assert_eq!(
            after_navigation.observation.as_ref().unwrap().mode,
            "regional_capture"
        );
        let current = wechat::read_current(&after_navigation, 100).unwrap();
        assert_eq!(
            baseline
                .items
                .iter()
                .map(|item| &item.text)
                .collect::<Vec<_>>(),
            current
                .items
                .iter()
                .map(|item| &item.text)
                .collect::<Vec<_>>(),
        );
        // 主动停止自己的事件订阅，不触碰微信进程。恢复前必须整体重新同步。
        if let Some(events) = session.connected.as_mut().unwrap()._events.take() {
            events.shutdown().await;
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let after = session.read(100).await.unwrap();
        assert!(session.generation > first_generation);
        assert_eq!(after.observation.as_ref().unwrap().mode, "full_capture");
        let generation = session.generation;
        // 真正关闭诊断方的无障碍连接，验证下一次读取重新发现而不是使用旧索引。
        session
            .connected
            .as_ref()
            .unwrap()
            .bus
            .clone()
            .close()
            .await
            .unwrap();
        let after = session.read(100).await.unwrap();
        assert!(session.generation > generation);
        let current = wechat::read_current(&after, 100).unwrap();
        assert!(baseline.chat == current.chat, "chat changed; title omitted");
        assert_eq!(baseline.items.len(), current.items.len());
        assert!(
            baseline.items.iter().map(|i| &i.text).collect::<Vec<_>>()
                == current.items.iter().map(|i| &i.text).collect::<Vec<_>>(),
            "message mismatch; contents omitted"
        );
        let old = session.config.process_start_time.unwrap();
        session.config.process_start_time = Some(old + 1);
        assert!(matches!(
            session.read(100).await,
            Err(ReadError::ProcessNotFound)
        ));
        session.shutdown().await;
        println!("live state lifecycle passed; no UI actions");
    }
}
