// SPDX-License-Identifier: MIT
//! Causal diagnostics use existing notification metadata only; never query the UI.
use super::Invalidation;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
#[cfg(target_os = "linux")]
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
pub(super) struct TraceState {
    id: OnceLock<u64>,
    #[cfg(target_os = "linux")]
    regions: Mutex<HashMap<(String, String), &'static str>>,
}
#[derive(Default)]
pub(in crate::ui) struct Change<'a> {
    pub source: &'static str,
    pub signal: &'a str,
    pub interface: &'static str,
    pub detail: &'static str,
    pub region: &'static str,
    pub object_id: Option<u64>,
    pub window: Option<u32>,
    pub atom: Option<u32>,
}

#[cfg(target_os = "linux")]
pub(in crate::ui) fn enabled() -> bool {
    tracing::enabled!(target: "wechat_ui_daemon::telemetry::invalidation", tracing::Level::TRACE)
}

impl Invalidation {
    pub(in crate::ui) fn trace_id(&self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        *self
            .trace
            .id
            .get_or_init(|| NEXT.fetch_add(1, Ordering::Relaxed))
    }
    pub(in crate::ui) fn changed_by(&self, cause: Change<'_>) {
        let version = self.version.fetch_add(1, Ordering::AcqRel) + 1;
        self.trace_change(cause, version, true);
    }
    #[cfg(target_os = "linux")]
    pub(in crate::ui) fn trace_ignored(&self, cause: Change<'_>) {
        self.trace_change(cause, self.version(), false);
    }
    fn trace_change(&self, cause: Change<'_>, version: u64, invalidated: bool) {
        tracing::trace!(target: "wechat_ui_daemon::telemetry::invalidation",
            event="message_invalidation", watch_id=self.trace_id(), version,
            invalidated, source=cause.source, interface=cause.interface, signal=cause.signal, detail=cause.detail,
            region=cause.region,
            object_id=cause.object_id.map(|id|format!("{id:016x}")).as_deref().unwrap_or(""),
            window=cause.window.unwrap_or(0), atom=cause.atom.unwrap_or(0));
    }
    #[cfg(target_os = "linux")]
    pub(in crate::ui) fn bind_regions(&self, regions: Vec<((String, String), &'static str)>) {
        *self.trace.regions.lock().unwrap_or_else(|e| e.into_inner()) =
            regions.into_iter().collect();
    }
    #[cfg(target_os = "linux")]
    pub(in crate::ui) fn event_region(&self, sender: &str, path: &str) -> &'static str {
        if self.is_editor(sender, path) {
            return "editor";
        }
        self.trace
            .regions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(sender.into(), path.into()))
            .copied()
            .unwrap_or("unknown")
    }
}
