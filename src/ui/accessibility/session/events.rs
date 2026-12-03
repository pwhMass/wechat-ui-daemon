// SPDX-License-Identifier: MIT
use crate::{error::ReadError, ui::invalidation::Invalidation};
use atspi::{
    ObjectRefOwned,
    proxy::registry::RegistryProxy,
    zbus::{Connection, MatchRule, MessageStream, message::Type},
};
use futures_lite::StreamExt;
use std::sync::{Arc, atomic::Ordering};
use tokio::sync::oneshot;

pub(super) struct EventWatch {
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl EventWatch {
    pub(super) async fn start(
        bus: &Connection,
        root: &ObjectRefOwned,
        state: Arc<Invalidation>,
    ) -> Result<Self, ReadError> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(
                root.name()
                    .ok_or(ReadError::AccessibilityUnavailable)?
                    .as_str(),
            )
            .map_err(|_| ReadError::AccessibilityUnavailable)?
            .build();
        let mut stream = MessageStream::for_match_rule(rule, bus, Some(4096))
            .await
            .map_err(|_| ReadError::AccessibilityUnavailable)?;
        let registry = RegistryProxy::new(bus)
            .await
            .map_err(|_| ReadError::AccessibilityUnavailable)?;
        // 当前 Ubuntu Registry 使用 RegisterEvent(s)。不兼容的版本降级为完整采集，
        // 不把“只添加 D-Bus match、没有成功注册”伪报成健康的事件监听。
        let mut registered = Vec::new();
        for event in ["object", "window", "focus"] {
            if registry.register_event(event).await.is_err() {
                for event in registered {
                    let _ = registry.deregister_event(event).await;
                }
                return Err(ReadError::AccessibilityUnavailable);
            }
            registered.push(event);
        }
        let registry_bus = bus.clone();
        let (stop, mut stopped) = oneshot::channel();
        state.events_healthy.store(true, Ordering::Release);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _=&mut stopped=>break,
                    message=stream.next()=>match message {
                        Some(Ok(message))=> {
                            let header=message.header();
                            if header.interface().is_some_and(|i|i.as_str().starts_with("org.a11y.atspi.Event.") || i.as_str()=="org.a11y.atspi.Cache") {
                                // 不解析/记录消息正文，不为每条通知排队一次采集。
                                state.changed();
                            }
                        }
                        // 流错误/关闭包含不可恢复的缺口，重建前禁止使用定位缓存。
                        Some(Err(_))|None=>break,
                    }
                }
            }
            state.event_lost();
            if let Ok(registry) = RegistryProxy::new(&registry_bus).await {
                for event in registered {
                    let _ = registry.deregister_event(event).await;
                }
            }
        });
        Ok(Self {
            stop: Some(stop),
            task: Some(task),
        })
    }
    pub(super) async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}
impl Drop for EventWatch {
    fn drop(&mut self) {
        // 即使上层请求 future 被取消，task 仍自行注销；它只接收通知，没有延迟 UI 动作。
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}
