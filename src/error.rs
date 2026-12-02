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
        })
    }
}

impl std::error::Error for ReadError {}
