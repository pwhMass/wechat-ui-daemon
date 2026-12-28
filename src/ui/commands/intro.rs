// SPDX-License-Identifier: MIT
use super::Backend;
use crate::{
    error::ReadError,
    telemetry,
    ui::{startup::Startup, x11},
};
use std::sync::Arc;

pub(in crate::ui) async fn dismiss(
    config: &Backend,
    signal: &Arc<Startup>,
) -> Result<(), ReadError> {
    if !signal.armed() {
        return Ok(());
    }
    telemetry::measure("startup_intro", async {
        let guard = crate::runtime::linux::trial::automatic()?;
        let (target, revision, bound) = {
            let mut session = config.session.lock().await;
            let Some((target, revision)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), session.intro_target())
                    .await
                    .map_err(|_| ReadError::CaptureTimedOut)??
            else {
                return Ok(());
            };
            let bound = session.bound_config();
            session.invalidate();
            (target, revision, bound)
        };
        // 准备时发生窗口变化可以等下一次事件重查；真正发起关闭后不自动重试。
        let signal = signal.clone();
        let context = telemetry::Context::current();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            context.sync_scope(|| {
                x11::close_intro(&bound, &target, || {
                    if revision.topology_is_current() {
                        signal.finish();
                        Ok(())
                    } else {
                        Err(ReadError::WindowChanged)
                    }
                })
            })
        })
        .await
        .map_err(|_| ReadError::ActionOutcomeUnknown)??;
        tracing::info!("closed the recognized WeChat first-run introduction");
        Ok(())
    })
    .await
}
