// SPDX-License-Identifier: MIT
//! 窗口事件只合并通知；实际检查和关闭始终由现有串行 worker 执行。
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

pub(super) struct Startup {
    armed: AtomicBool,
    wake: Notify,
}
impl Startup {
    pub(super) fn new() -> Self {
        Self {
            armed: AtomicBool::new(true),
            wake: Notify::new(),
        }
    }
    pub(super) fn request(&self) {
        if self.armed.load(Ordering::Acquire) {
            self.wake.notify_one();
        }
    }
    pub(super) fn finish(&self) {
        self.armed.store(false, Ordering::Release);
    }
    pub(super) async fn notified(&self) {
        self.wake.notified().await;
    }
    pub(super) fn armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn events_coalesce_and_stop_waking_after_one_close_attempt() {
        let signal = Startup::new();
        signal.request();
        signal.request();
        signal.notified().await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), signal.notified())
                .await
                .is_err()
        );
        signal.finish();
        signal.request();
        assert!(!signal.armed());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), signal.notified())
                .await
                .is_err()
        );
    }
}
