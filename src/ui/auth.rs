// SPDX-License-Identifier: MIT
//! Login lifetime is independent of the process and accessibility connection.
use crate::{error::ReadError, login::LoginState};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, AtomicU64, Ordering},
};
use tokio::sync::Notify;

#[derive(Default)]
struct Observed {
    state: Option<LoginState>,
    authenticated: Option<bool>,
    revision: u64,
}

#[derive(Default)]
pub(super) struct LoginSession {
    generation: AtomicU64,
    hints: AtomicU64,
    observed: Mutex<Observed>,
    wake: Notify,
}

impl LoginSession {
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub(super) fn revision(&self) -> u64 {
        self.hints.load(Ordering::Acquire)
    }
    pub(super) fn hint(&self) {
        self.hints.fetch_add(1, Ordering::AcqRel);
        self.wake.notify_one();
    }
    pub(super) async fn notified(&self) {
        self.wake.notified().await;
    }
    pub(super) fn awaiting_main(&self) -> bool {
        self.observed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            != Some(LoginState::LoggedIn)
    }
    pub(super) fn needs_check(&self) -> bool {
        let state = self.observed.lock().unwrap_or_else(|e| e.into_inner());
        matches!(
            state.state,
            None | Some(LoginState::Unknown | LoginState::BlockedByPopup)
        ) || state.revision != self.revision()
    }
    /// Unknown and an obstructing popup suspend actions, but do not establish
    /// logout. Only a definite login-page boundary revokes the old generation.
    pub(super) fn observe(&self, value: LoginState, revision: u64) -> bool {
        let mut state = self.observed.lock().unwrap_or_else(|e| e.into_inner());
        let authenticated = match value {
            LoginState::LoggedIn => Some(true),
            LoginState::LoginRequired
            | LoginState::WaitingForScan
            | LoginState::WaitingForConfirmation
            | LoginState::QrExpired => Some(false),
            LoginState::Unknown | LoginState::BlockedByPopup => None,
        };
        let changed = authenticated.is_some_and(|next| {
            state.authenticated != Some(next) && (!next || state.authenticated == Some(false))
        });
        if changed {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(value) = authenticated {
            state.authenticated = Some(value);
        }
        state.state = Some(value);
        state.revision = revision;
        changed
    }
    pub(super) fn check(&self, generation: u64) -> Result<(), ReadError> {
        let state = self.observed.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            state.state,
            Some(
                LoginState::LoginRequired
                    | LoginState::WaitingForScan
                    | LoginState::WaitingForConfirmation
                    | LoginState::QrExpired
            )
        ) {
            return Err(ReadError::WechatNotLoggedIn);
        }
        if self.generation() != generation {
            return Err(ReadError::LoginSessionChanged);
        }
        if state.revision != self.revision() {
            return Err(ReadError::LoginUnknown);
        }
        match state.state {
            Some(LoginState::LoggedIn) => Ok(()),
            Some(LoginState::BlockedByPopup) => Err(ReadError::PopupBlocked),
            _ => Err(ReadError::LoginUnknown),
        }
    }
    pub(super) fn lease(self: &Arc<Self>) -> Lease {
        Lease {
            state: self.clone(),
            generation: self.generation(),
        }
    }
}

#[derive(Clone)]
pub(super) struct Lease {
    state: Arc<LoginSession>,
    generation: u64,
}
impl Lease {
    pub(super) fn check(&self) -> Result<(), ReadError> {
        self.state.check(self.generation)
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Effect {
    Draft = 1,
    Paste = 2,
    Send = 3,
}

/// These flags affect correctness and are recorded even with telemetry disabled.
#[derive(Clone)]
pub(super) struct Operation {
    lease: Lease,
    effect: Arc<AtomicU8>,
    enabled: bool,
}
tokio::task_local! { static CURRENT: Operation; }
impl Operation {
    pub(super) fn new(state: &Arc<LoginSession>, generation: u64, enabled: bool) -> Self {
        Self {
            lease: Lease {
                state: state.clone(),
                generation,
            },
            effect: Arc::new(AtomicU8::new(0)),
            enabled,
        }
    }
    pub(super) async fn scope<T>(&self, future: impl std::future::Future<Output = T>) -> T {
        CURRENT.scope(self.clone(), future).await
    }
    pub(super) fn current() -> Option<Self> {
        CURRENT.try_with(Clone::clone).ok()
    }
    pub(super) fn check(&self) -> Result<(), ReadError> {
        if self.enabled {
            self.lease.check()
        } else {
            Ok(())
        }
    }
    pub(super) fn before(&self, effect: Effect) -> Result<(), ReadError> {
        self.check()?;
        if self.enabled {
            self.effect.fetch_max(effect as u8, Ordering::AcqRel);
        }
        Ok(())
    }
    pub(super) fn finish<T>(
        &self,
        result: Result<T, ReadError>,
        operation: &str,
    ) -> Result<T, ReadError> {
        let Err(error) = self.check() else {
            return result;
        };
        Err(match self.effect.load(Ordering::Acquire) {
            3 => ReadError::SendOutcomeUnknown,
            2 if operation == "send_image" => ReadError::ImagePrepareUnknown,
            2 if operation == "send_file" => ReadError::FilePrepareUnknown,
            2 => ReadError::AttachmentPrepareUnknown,
            1 => ReadError::DraftOutcomeUnknown,
            _ => error,
        })
    }
}
pub(super) fn before(effect: Effect) -> Result<(), ReadError> {
    Operation::current().map_or(Ok(()), |op| op.before(effect))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_process_relogin_revokes_old_handles_and_pending_work() {
        let state = Arc::new(LoginSession::default());
        state.observe(LoginState::LoggedIn, 0);
        let original = state.lease();
        let old_generation = state.generation();
        state.hint();
        assert_eq!(original.check(), Err(ReadError::LoginUnknown));
        assert!(state.observe(LoginState::LoginRequired, state.revision()));
        assert_eq!(original.check(), Err(ReadError::WechatNotLoggedIn));
        let logged_out_generation = state.generation();
        assert!(!state.observe(LoginState::WaitingForConfirmation, state.revision()));
        assert!(state.observe(LoginState::LoggedIn, state.revision()));
        assert_eq!(
            state.check(old_generation),
            Err(ReadError::LoginSessionChanged)
        );
        assert_eq!(
            state.check(logged_out_generation),
            Err(ReadError::LoginSessionChanged)
        );
        assert!(state.lease().check().is_ok());
    }
    #[test]
    fn popup_and_loading_do_not_invent_a_logout_and_late_hints_are_not_erased() {
        let state = Arc::new(LoginSession::default());
        state.observe(LoginState::LoggedIn, 0);
        let generation = state.generation();
        assert!(!state.observe(LoginState::BlockedByPopup, 0));
        assert_eq!(state.check(generation), Err(ReadError::PopupBlocked));
        assert!(!state.observe(LoginState::Unknown, 0));
        assert!(!state.observe(LoginState::LoggedIn, 0));
        assert_eq!(state.generation(), generation);
        let before = state.revision();
        state.hint();
        state.observe(LoginState::LoggedIn, before);
        assert!(state.needs_check());
        assert_eq!(state.check(generation), Err(ReadError::LoginUnknown));
    }
    #[tokio::test]
    async fn outcome_keeps_the_last_possible_side_effect_without_logs() {
        let state = Arc::new(LoginSession::default());
        state.observe(LoginState::LoggedIn, 0);
        for (effect, name, expected) in [
            (Effect::Draft, "draft", ReadError::DraftOutcomeUnknown),
            (Effect::Paste, "send_image", ReadError::ImagePrepareUnknown),
            (Effect::Paste, "send_file", ReadError::FilePrepareUnknown),
            (Effect::Send, "send", ReadError::SendOutcomeUnknown),
        ] {
            let op = Operation::new(&state, state.generation(), true);
            op.scope(async {
                super::before(effect).unwrap();
            })
            .await;
            state.hint();
            assert_eq!(op.finish(Ok(()), name), Err(expected));
            assert_eq!(op.before(Effect::Send), Err(ReadError::LoginUnknown));
            state.observe(LoginState::LoggedIn, state.revision());
        }
    }
}
