// SPDX-License-Identifier: MIT
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::watch;

/// 通知只使索引失效，不直接拼接正文补丁。generation 在读前/读后比较，避免刷新期间
/// 收到的通知被一次“清脏”覆盖。所有原子字段仅控制缓存，不能代替实际 UI 核对。
#[derive(Default)]
pub(super) struct Invalidation {
    version: AtomicU64,
    send_updates: watch::Sender<()>,
    pub(super) events_healthy: AtomicBool,
    pub(super) geometry_healthy: AtomicBool,
}
impl Invalidation {
    pub(super) fn changed(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
    }
    pub(super) fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
    pub(super) fn healthy(&self) -> bool {
        self.events_healthy.load(Ordering::Acquire) && self.geometry_healthy.load(Ordering::Acquire)
    }
    pub(super) fn subscribe_send_updates(&self) -> Option<watch::Receiver<()>> {
        self.events_healthy
            .load(Ordering::Acquire)
            .then(|| self.send_updates.subscribe())
    }
    pub(super) fn notify_send_update(&self) {
        self.send_updates.send_replace(());
    }
    pub(super) fn has_send_waiters(&self) -> bool {
        self.send_updates.receiver_count() != 0
    }
    pub(super) fn event_lost(&self) {
        self.events_healthy.store(false, Ordering::Release);
        self.changed();
        self.notify_send_update();
    }
    pub(super) fn geometry_lost(&self) {
        self.geometry_healthy.store(false, Ordering::Release);
        self.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notification_during_refresh_and_stream_loss_invalidate_old_revision() {
        let s = Invalidation::default();
        s.events_healthy.store(true, Ordering::Release);
        s.geometry_healthy.store(true, Ordering::Release);
        let before = s.version();
        s.changed();
        assert_ne!(before, s.version());
        assert!(s.healthy());
        let before = s.version();
        s.event_lost();
        assert!(!s.healthy());
        assert_ne!(before, s.version());
    }
}
