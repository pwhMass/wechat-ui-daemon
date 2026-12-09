// SPDX-License-Identifier: MIT
//! Body cache lifetime and coverage belong to the message region, not UI locators.
use super::super::capture::Captured;
use crate::{model::UiSnapshot, telemetry, ui::invalidation::Invalidation};
use std::time::{Duration, Instant};

pub(super) const MAX_STRUCTURE_AGE: Duration = Duration::from_secs(5);
struct Cached {
    captured: Captured,
    version: u64,
    built: Instant,
}
#[derive(Default)]
pub(super) struct MessageRegion {
    cached: Option<Cached>,
}

impl MessageRegion {
    pub(super) fn clear(&mut self) {
        self.cached = None;
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.cached.is_none()
    }
    pub(super) fn structure_at(&self) -> Option<u64> {
        self.cached
            .as_ref()
            .map(|c| c.captured.snapshot.captured_at_unix_ms)
    }
    pub(super) fn record(&mut self, captured: Captured, version: u64, built: Instant) {
        self.cached = Some(Cached {
            captured,
            version,
            built,
        });
    }
    pub(super) async fn reuse(
        &self,
        limit: usize,
        invalidation: &Invalidation,
    ) -> Result<(UiSnapshot, Instant), &'static str> {
        if crate::ui::invalidation::trace_enabled() {
            telemetry::Context::current().message_cache_revision(
                invalidation.trace_id(),
                "reuse",
                self.cached.as_ref().map(|c| c.version),
                invalidation.version(),
            );
        }
        let cached = self.cached.as_ref().ok_or("cache_empty")?;
        if let Some(reason) = cache_rejection(
            cached.built.elapsed(),
            cached.version,
            invalidation.version(),
            invalidation.healthy(),
        ) {
            return Err(reason);
        }
        if !covers(cached.captured.message_limit, limit) {
            return Err("cache_range_miss");
        }
        telemetry::Context::current().capture_path("checked_cache", "key_nodes");
        let snapshot = telemetry::measure(
            "check_key_nodes",
            super::checkpoints::refresh(&cached.captured),
        )
        .await
        .map_err(|e| e.code())?;
        // Notifications arriving during the key checks cannot be cleared by this read.
        if !cache_usable(
            cached.built.elapsed(),
            cached.version,
            invalidation.version(),
            invalidation.healthy(),
        ) {
            return Err("cache_changed_during_check");
        }
        Ok((snapshot, cached.built))
    }
}
fn covers(coverage: Option<usize>, requested: usize) -> bool {
    coverage.is_none_or(|n| requested <= n)
}
pub(super) fn cache_usable(age: Duration, captured: u64, current: u64, healthy: bool) -> bool {
    cache_rejection(age, captured, current, healthy).is_none()
}
fn cache_rejection(
    age: Duration,
    captured: u64,
    current: u64,
    healthy: bool,
) -> Option<&'static str> {
    if !healthy {
        Some("listener_unhealthy")
    } else if captured != current {
        Some("cache_invalidated")
    } else if age >= MAX_STRUCTURE_AGE {
        Some("cache_expired")
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn small_body_samples_cannot_answer_larger_requests() {
        assert!(covers(Some(2), 1));
        assert!(covers(Some(2), 2));
        assert!(!covers(Some(2), 3));
        assert!(covers(None, 100));
    }
}
