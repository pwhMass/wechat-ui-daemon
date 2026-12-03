// SPDX-License-Identifier: MIT

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    UnsupportedPlatform,
    ProcessNotFound,
    AmbiguousProcesses,
    SessionUnavailable,
    AccessibilityUnavailable,
    WechatNotAccessible,
    CaptureTimedOut,
    IncompleteSnapshot,
    NoCurrentConversation,
    AmbiguousConversation,
    InvalidLimit,
    Busy,
    WorkerUnavailable,
    LoginUnknown,
    QrUnavailable,
    X11Unavailable,
    WindowChanged,
    ActionOutcomeUnknown,
    InvalidLoginRequest,
    InvalidReadRequest,
    WechatNotLoggedIn,
    TargetNotFound,
    AmbiguousTarget,
    TargetNotVisible,
    ConversationChanged,
    ConversationNotOpened,
    InvalidDraftRequest,
    DraftNotEmpty,
    DraftEditorUnavailable,
    DraftOutcomeUnknown,
}

impl ReadError {
    pub fn code(self) -> &'static str {
        match self {
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::ProcessNotFound => "wechat_process_not_found",
            Self::AmbiguousProcesses => "ambiguous_wechat_processes",
            Self::SessionUnavailable => "session_unavailable",
            Self::AccessibilityUnavailable => "accessibility_unavailable",
            Self::WechatNotAccessible => "wechat_not_accessible",
            Self::CaptureTimedOut => "capture_timed_out",
            Self::IncompleteSnapshot => "incomplete_snapshot",
            Self::NoCurrentConversation => "no_current_conversation",
            Self::AmbiguousConversation => "ambiguous_conversation",
            Self::InvalidLimit => "invalid_limit",
            Self::Busy => "ui_busy",
            Self::WorkerUnavailable => "worker_unavailable",
            Self::LoginUnknown => "login_state_unknown",
            Self::QrUnavailable => "login_qr_unavailable",
            Self::X11Unavailable => "x11_unavailable",
            Self::WindowChanged => "login_window_changed",
            Self::ActionOutcomeUnknown => "login_action_outcome_unknown",
            Self::InvalidLoginRequest => "invalid_login_request",
            Self::InvalidReadRequest => "invalid_read_request",
            Self::WechatNotLoggedIn => "wechat_not_logged_in",
            Self::TargetNotFound => "conversation_not_found",
            Self::AmbiguousTarget => "ambiguous_target_conversation",
            Self::TargetNotVisible => "conversation_not_fully_visible",
            Self::ConversationChanged => "conversation_changed",
            Self::ConversationNotOpened => "conversation_not_opened",
            Self::InvalidDraftRequest => "invalid_draft_request",
            Self::DraftNotEmpty => "draft_not_empty",
            Self::DraftEditorUnavailable => "draft_editor_unavailable",
            Self::DraftOutcomeUnknown => "draft_outcome_unknown",
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedPlatform => "UI reading requires Linux; the HTTP daemon is available on this platform",
            Self::ProcessNotFound => "no matching WeChat process owned by the daemon user was found",
            Self::AmbiguousProcesses => "multiple WeChat instances were found; stop extra instances under the runtime user",
            Self::SessionUnavailable => "cannot access the WeChat session bus; run as the WeChat user or configure its session bus address",
            Self::AccessibilityUnavailable => "cannot connect to the accessibility bus",
            Self::WechatNotAccessible => "WeChat has no registered accessibility root; enable QT_LINUX_ACCESSIBILITY_ALWAYS_ON before starting WeChat",
            Self::CaptureTimedOut => "the read-only UI capture exceeded its time budget",
            Self::IncompleteSnapshot => "the UI changed, a read failed, or a capture limit was reached; capture again before reading messages",
            Self::NoCurrentConversation => "the current conversation could not be identified from its message list, editor and title",
            Self::AmbiguousConversation => "more than one visible conversation or message area matched",
            Self::InvalidLimit => "limit must be an integer between 1 and 100",
            Self::Busy => "the bounded UI read queue is full",
            Self::WorkerUnavailable => "the UI read worker is unavailable",
            Self::LoginUnknown => "the current UI cannot be uniquely identified as a supported login page",
            Self::QrUnavailable => "no current scannable login QR code is visible; request QR login first or refresh an expired code",
            Self::X11Unavailable => "cannot access the bound WeChat X11 display or its supported image format",
            Self::WindowChanged => "the login window is ambiguous, obscured, or changed; inspect status again",
            Self::ActionOutcomeUnknown => "the login action may have taken effect; query login status before deciding whether to retry",
            Self::InvalidLoginRequest => "expected a JSON object with method set to auto or qr",
            Self::InvalidReadRequest => "expected target kind file_transfer or name with a nonblank name of at most 256 characters and no control characters, plus an optional limit",
            Self::WechatNotLoggedIn => "the current UI is not logged in; complete login before selecting a conversation",
            Self::TargetNotFound => "no exact title matched in the current visible chat list; this operation does not search or scroll",
            Self::AmbiguousTarget => "multiple chat rows matched the requested title; the target cannot be uniquely identified",
            Self::TargetNotVisible => "the matching row is disabled, truncated or not fully inside its visible chat area",
            Self::ConversationChanged => "the chat list or window changed during selection; inspect the current UI before retrying",
            Self::ConversationNotOpened => "the requested conversation could not be verified; selection may have changed, so inspect the current UI before retrying",
            Self::InvalidDraftRequest => "expected a valid target and text containing 1 to 2000 Unicode scalar values; only newline and tab control characters are allowed",
            Self::DraftNotEmpty => "the conversation already has a draft; it was not overwritten",
            Self::DraftEditorUnavailable => "the requested chat has no unique visible, enabled and readable editable text control",
            Self::DraftOutcomeUnknown => "text may have been written but the exact draft could not be verified; inspect the editor before retrying",
        })
    }
}

impl std::error::Error for ReadError {}
