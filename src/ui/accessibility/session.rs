// SPDX-License-Identifier: MIT
use crate::{
    error::ReadError,
    model::{UiObservation, UiSnapshot},
    telemetry,
    ui::{Target, UiConfig, invalidation::Invalidation, x11},
    wechat,
};
use atspi::{
    ObjectRefOwned,
    zbus::{Connection, fdo::DBusProxy},
};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

mod checkpoints;
mod draft_access;
mod events;
mod send_access;

pub(in crate::ui) use draft_access::DraftAccess;
pub(in crate::ui) use send_access::{SendAccess, SendEditor};

const MAX_STRUCTURE_AGE: Duration = Duration::from_secs(5);

struct Connected {
    bus: Connection,
    root: ObjectRefOwned,
    invalidation: Arc<Invalidation>,
    _events: Option<events::EventWatch>,
    geometry: Option<x11::GeometryWatch>,
    opened: Instant,
}

struct Cached {
    captured: super::capture::Captured,
    version: u64,
    built: Instant,
    structure_at: u64,
}

struct WriteIndex {
    captured: super::capture::Captured,
    built: Instant,
}

/// 一个 worker 只持有一个 Session。稳定读取只检查四个关键节点，并复用消息行；
/// 草稿另持定位索引，但空草稿判断、写入和回读都直接查询输入框。
pub(in crate::ui) struct Session {
    config: UiConfig,
    connected: Option<Connected>,
    cached: Option<Cached>,
    write_index: Option<WriteIndex>,
    generation: u64,
    revision: u64,
}

impl Session {
    pub(in crate::ui) fn bound_config(&self) -> UiConfig {
        self.config.clone()
    }
    pub(in crate::ui) fn new(config: UiConfig) -> Self {
        Self {
            config,
            connected: None,
            cached: None,
            write_index: None,
            generation: 0,
            revision: 0,
        }
    }

    pub(in crate::ui) fn invalidate(&mut self) {
        self.write_index = None;
        self.invalidate_messages();
    }

    pub(in crate::ui) fn invalidate_messages(&mut self) {
        // 只保留定位引用及原到期时间。正文、空草稿结论与消息观察值都不能跨命令复用。
        self.cached = None;
        if let Some(c) = &self.connected {
            c.invalidation.changed();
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
                match c.root.name() {
                    Some(name) => {
                        proxy
                            .get_connection_unix_process_id(name.clone().into())
                            .await
                            .ok()
                            == Some(pid)
                    }
                    None => false,
                }
            };
            if !owner_ok
                || (!c.invalidation.healthy() && c.opened.elapsed() > Duration::from_secs(1))
            {
                self.connected = None;
                self.cached = None;
                self.write_index = None;
            }
        }
        if self.connected.is_none() {
            let (bus, root, _) = super::connection::connect_root(&self.config).await?;
            let invalidation = Arc::new(Invalidation::default());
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
                opened: Instant::now(),
            });
        }
        Ok(())
    }

    async fn capture_bound(&self) -> Result<super::capture::Captured, ReadError> {
        let c = self.connected.as_ref().unwrap();
        super::capture::capture_on(&c.bus, &c.root, self.config.pid.unwrap()).await
    }

    pub(in crate::ui) async fn full(&mut self) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        self.full_connected().await
    }

    async fn full_connected(&mut self) -> Result<UiSnapshot, ReadError> {
        // 完整重同步失败后不能重新启用之前的索引。
        self.cached = None;
        self.write_index = None;
        let start = Instant::now();
        // 采集前后的版本来自同一连接。这里不再重新发现应用或更换监听器。
        let before = self.connected.as_ref().unwrap().invalidation.version();
        let captured = self.capture_bound().await?;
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
        let mut output = captured.snapshot.clone();
        if !output.truncated && output.issues.is_empty() {
            self.write_index = Some(WriteIndex {
                captured: captured.clone(),
                built: start,
            });
        }
        // 通知在采集期间到达时，完整快照仍按原接口返回，但不能作为下一次局部读取的干净索引。
        self.cached = if !output.truncated
            && output.issues.is_empty()
            && before == c.invalidation.version()
        {
            Some(Cached {
                structure_at: captured.snapshot.captured_at_unix_ms,
                captured,
                version: before,
                built: start,
            })
        } else {
            None
        };
        self.annotate(&mut output, "full_capture", start);
        Ok(output)
    }

    fn annotate(&mut self, snapshot: &mut UiSnapshot, mode: &str, built: Instant) {
        self.revision += 1;
        let c = self.connected.as_ref().unwrap();
        snapshot.observation = Some(UiObservation {
            instance_generation: self.generation,
            revision: self.revision,
            mode: mode.into(),
            structure_captured_at_unix_ms: self
                .cached
                .as_ref()
                .map_or(snapshot.captured_at_unix_ms, |c| c.structure_at),
            structure_age_ms: built.elapsed().as_millis() as u64,
            structure_max_age_ms: MAX_STRUCTURE_AGE.as_millis() as u64,
            event_watch_healthy: c.invalidation.events_healthy.load(Ordering::Acquire),
            geometry_watch_healthy: c.invalidation.geometry_healthy.load(Ordering::Acquire),
        });
    }

    pub(in crate::ui) async fn read(&mut self) -> Result<UiSnapshot, ReadError> {
        self.ensure().await?;
        let c = self.connected.as_ref().unwrap();
        let Some(cached) = self.cached.as_ref().filter(|cached| {
            cache_usable(
                cached.built.elapsed(),
                cached.version,
                c.invalidation.version(),
                c.invalidation.healthy(),
            )
        }) else {
            return self.full_connected().await;
        };
        // 两次校验都以缓存生成时的版本为准。通知可能在第一次校验通过后立即到达。
        let version = cached.version;
        let built = cached.built;
        let attempt =
            telemetry::measure("check_key_nodes", checkpoints::refresh(&cached.captured)).await;
        match attempt {
            Ok(mut snapshot)
                if cache_usable(
                    built.elapsed(),
                    version,
                    c.invalidation.version(),
                    c.invalidation.healthy(),
                ) =>
            {
                self.annotate(&mut snapshot, "checked_cache", built);
                Ok(snapshot)
            }
            // 局部查询失败只允许转为一次完整只读采集，不能执行或重试任何 UI 动作。
            _ => {
                self.cached = None;
                self.full_connected().await
            }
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
            self.capture_bound().await
        })
        .await
        .map_err(|_| ReadError::CaptureTimedOut)??;
        super::draft::set_draft(captured, &self.config, requested, expected, text).await
    }

    pub(in crate::ui) async fn draft_target(
        &mut self,
        requested: &wechat::ConversationTarget,
    ) -> Result<Option<DraftAccess>, ReadError> {
        self.ensure().await?;
        let reusable = self.write_index.as_ref().is_some_and(|index| {
            index.built.elapsed() < MAX_STRUCTURE_AGE
                && self.connected.as_ref().unwrap().invalidation.healthy()
        });
        if reusable {
            let captured = self.write_index.as_ref().unwrap().captured.clone();
            if let Ok(access) = DraftAccess::open(captured, self.config.clone(), requested).await {
                return Ok(access);
            }
        }
        self.full_connected().await?;
        let captured = match &self.write_index {
            Some(index) => index.captured.clone(),
            None => return Err(ReadError::IncompleteSnapshot),
        };
        DraftAccess::open(captured, self.config.clone(), requested).await
    }

    pub(in crate::ui) async fn send_access(&mut self) -> Result<SendAccess, ReadError> {
        self.ensure().await?;
        if let Ok(access) = self.current_send_access() {
            return Ok(access);
        }
        self.full_connected().await?;
        self.current_send_access()
    }

    pub(in crate::ui) fn send_updates(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        self.connected
            .as_ref()?
            .invalidation
            .subscribe_send_updates()
    }

    pub(in crate::ui) fn current_send_editor(
        &self,
        editor: &crate::draft::Editor,
    ) -> Result<SendEditor, ReadError> {
        let index = self
            .write_index
            .as_ref()
            .ok_or(ReadError::SendControlUnavailable)?;
        SendEditor::new(&index.captured, &self.config, editor)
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
        if index.built.elapsed() >= MAX_STRUCTURE_AGE || !connected.invalidation.healthy() {
            return Err(ReadError::IncompleteSnapshot);
        }
        SendAccess::new(
            index.captured.clone(),
            self.config.clone(),
            index.built,
            connected.invalidation.clone(),
        )
    }

    pub(in crate::ui) async fn shutdown(&mut self) {
        self.cached = None;
        self.write_index = None;
        if let Some(mut c) = self.connected.take()
            && let Some(events) = c._events.take()
        {
            events.shutdown().await;
        }
    }
}

fn cache_usable(age: Duration, captured: u64, current: u64, healthy: bool) -> bool {
    healthy && age < MAX_STRUCTURE_AGE && captured == current
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let first = session.full().await.unwrap();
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
        assert!(session.cached.is_none());
        assert!(session.write_index.is_some());
        // 只取得草稿访问上下文，验证定位复用与实时空草稿读取，不调用写方法。
        assert!(
            session
                .draft_target(&wechat::ConversationTarget::FileTransfer {})
                .await
                .unwrap()
                .is_some()
        );
        // 主动停止自己的事件订阅，不触碰微信进程。恢复前必须整体重新同步。
        if let Some(events) = session.connected.as_mut().unwrap()._events.take() {
            events.shutdown().await;
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let after = session.read().await.unwrap();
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
        let after = session.read().await.unwrap();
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
            session.read().await,
            Err(ReadError::ProcessNotFound)
        ));
        session.shutdown().await;
        println!("live state lifecycle passed; no UI actions");
    }
}
