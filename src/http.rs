// SPDX-License-Identifier: MIT

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{
        DefaultBodyLimit, Query, State,
        rejection::{BytesRejection, JsonRejection, QueryRejection},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "linux", test))]
pub(crate) mod auth;

use crate::{
    draft::DraftRequest,
    error::ReadError,
    file_send::{FileRequest, FileUpload},
    image_send::{ImageRequest, MAX_IMAGE_BYTES},
    login::{LoginRequest, LoginResult, LoginStatus},
    model::{CurrentMessages, UiSnapshot},
    send::SendRequest,
    ui::UiService,
    wechat,
};

pub fn router(ui: UiService) -> Router {
    crate::telemetry::http(routes(ui))
}

#[cfg(target_os = "linux")]
pub(crate) fn trial_routes(ui: UiService) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/messages/read", post(read_messages))
        .route("/v1/messages/send", post(send_message))
        .route("/v1/wechat/login/status", get(login_status))
        .route("/v1/wechat/login/qr", get(login_qr))
        .with_state(ui)
}

pub(crate) fn routes(ui: UiService) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/messages/read", post(read_messages))
        .route("/v1/messages/send", post(send_message))
        .route("/v1/messages/send-file", post(send_file))
        .route(
            "/v1/messages/send-image",
            post(send_image).layer(DefaultBodyLimit::max(MAX_IMAGE_BYTES)),
        )
        .route("/v1/wechat/login/status", get(login_status))
        .route("/v1/wechat/login/qr", get(login_qr))
        .route("/v1/wechat/login/start", post(start_login))
        .with_state(ui)
}

/// 混合压测专用；正式 daemon 不挂载控件树、current 和 draft。
pub fn mixed_diagnostic_router(ui: UiService) -> Router {
    crate::telemetry::http(
        routes(ui.clone())
            .route("/v1/wechat/ui-tree", get(ui_tree).with_state(ui.clone()))
            .route(
                "/v1/messages/current",
                get(current_messages).with_state(ui.clone()),
            )
            .route("/v1/messages/draft", post(prepare_draft).with_state(ui)),
    )
}

/// 诊断服务器仅暴露查询端点，避免压测配置错误触发草稿、发送或登录动作。
pub fn readonly_router(ui: UiService) -> Router {
    crate::telemetry::http(readonly_routes().with_state(ui))
}

/// 显式启用的草稿诊断入口；不暴露发送、登录操作或通用 UI 动作。
pub fn draft_diagnostic_router(ui: UiService) -> Router {
    crate::telemetry::http(
        readonly_routes()
            .route("/v1/messages/draft", post(prepare_draft))
            .with_state(ui),
    )
}

fn readonly_routes() -> Router<UiService> {
    Router::new()
        .route("/health", get(health))
        .route("/v1/messages/current", get(current_messages))
        .route("/v1/messages/read", post(read_messages))
        .route("/v1/wechat/login/status", get(login_status))
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    service: &'static str,
    version: &'static str,
}

// 只报告 daemon 自身状态，不代表微信已登录或 UI 后端已经连接。
async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        service: env!("CARGO_PKG_NAME"),
        version: env!("CARGO_PKG_VERSION"),
    })
}

async fn ui_tree(State(ui): State<UiService>) -> Result<Json<UiSnapshot>, ReadError> {
    ui.snapshot().await.map(Json)
}

async fn login_status(State(ui): State<UiService>) -> Result<impl IntoResponse, ReadError> {
    let status: LoginStatus = ui.login_status().await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)))
}

async fn login_qr(State(ui): State<UiService>) -> Result<Response, ReadError> {
    let image = ui.login_qr().await?;
    let mut response = image.png.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert(header::PRAGMA, "no-cache".parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response.headers_mut().insert(
        "x-captured-at-unix-ms",
        image.captured_at_unix_ms.to_string().parse().unwrap(),
    );
    Ok(response)
}

// 用 Result 接收提取器的拒绝结果，才能统一转成项目的 JSON 错误，
// 而不是让 Axum 直接返回默认解析错误正文；业务操作只在参数有效后进入 UI 队列。
async fn start_login(
    State(ui): State<UiService>,
    request: Result<Json<LoginRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ReadError> {
    let Json(request) = request.map_err(|_| ReadError::InvalidLoginRequest)?;
    let result: LoginResult = ui.start_login(request.method).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadOptions {
    limit: Option<usize>,
}

async fn read_messages(
    State(ui): State<UiService>,
    request: Result<Json<wechat::ReadRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ReadError> {
    let Json(request) = request.map_err(|_| ReadError::InvalidReadRequest)?;
    #[cfg(target_os = "linux")]
    crate::runtime::linux::trial::check(&request.target)?;
    let messages = ui.read_messages(request).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(messages)))
}

async fn prepare_draft(
    State(ui): State<UiService>,
    request: Result<Json<DraftRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ReadError> {
    let Json(request) = request.map_err(|_| ReadError::InvalidDraftRequest)?;
    let result = ui.prepare_draft(request).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

async fn current_messages(
    State(ui): State<UiService>,
    query: Result<Query<ReadOptions>, QueryRejection>,
) -> Result<Json<CurrentMessages>, ReadError> {
    let Query(options) = query.map_err(|_| ReadError::InvalidLimit)?;
    let limit = options.limit.unwrap_or(wechat::DEFAULT_LIMIT);
    ui.current_messages(limit).await.map(Json)
}

async fn send_message(
    State(ui): State<UiService>,
    request: Result<Json<SendRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ReadError> {
    let Json(request) = request.map_err(|_| ReadError::InvalidSendRequest)?;
    #[cfg(target_os = "linux")]
    crate::runtime::linux::trial::check(&request.target)?;
    let result = ui.send_message(request).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

async fn send_image(
    State(ui): State<UiService>,
    target: Result<Query<wechat::ConversationTarget>, QueryRejection>,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<impl IntoResponse, ReadError> {
    let Query(target) = target.map_err(|_| ReadError::InvalidImage)?;
    let bytes = bytes.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ReadError::ImageTooLarge
        } else {
            ReadError::InvalidImage
        }
    })?;
    let request = ImageRequest::new(target, bytes)?;
    let result = ui.send_image(request).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

async fn send_file(
    State(ui): State<UiService>,
    upload: Result<Query<FileUpload>, QueryRejection>,
    body: Body,
) -> Result<impl IntoResponse, ReadError> {
    let Query(upload) = upload.map_err(|_| ReadError::InvalidFile)?;
    let (target, filename) = upload.into_parts();
    let request = crate::telemetry::measure(
        "file_upload",
        FileRequest::from_upload(target, filename, body),
    )
    .await?;
    let result = ui.send_file(request).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

impl IntoResponse for ReadError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::ImageTooLarge | Self::FileTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::FileStorageUnavailable => StatusCode::INSUFFICIENT_STORAGE,
            Self::UnsupportedImage => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::UnsupportedPlatform => StatusCode::NOT_IMPLEMENTED,
            Self::ProcessNotFound | Self::TargetNotFound => StatusCode::NOT_FOUND,
            Self::AmbiguousProcesses
            | Self::WechatNotAccessible
            | Self::NoCurrentConversation
            | Self::AmbiguousConversation
            | Self::LoginUnknown
            | Self::PopupBlocked
            | Self::QrUnavailable
            | Self::WindowChanged
            | Self::ActionOutcomeUnknown
            | Self::WechatNotLoggedIn
            | Self::LoginSessionChanged
            | Self::AmbiguousTarget
            | Self::TargetNotVisible
            | Self::SearchNotEmpty
            | Self::ConversationChanged
            | Self::ConversationNotOpened
            | Self::DraftNotEmpty
            | Self::DraftEditorUnavailable
            | Self::DraftOutcomeUnknown
            | Self::ImagePrepareUnknown
            | Self::AttachmentPrepareUnknown
            | Self::FilePrepareUnknown
            | Self::SendControlUnavailable
            | Self::SendOutcomeUnknown => StatusCode::CONFLICT,
            Self::CaptureTimedOut => StatusCode::GATEWAY_TIMEOUT,
            Self::InvalidLimit
            | Self::InvalidLoginRequest
            | Self::InvalidReadRequest
            | Self::InvalidDraftRequest
            | Self::InvalidSendRequest => StatusCode::BAD_REQUEST,
            Self::InvalidImage | Self::InvalidFile => StatusCode::BAD_REQUEST,
            Self::Busy => StatusCode::TOO_MANY_REQUESTS,
            Self::SessionUnavailable
            | Self::AccessibilityUnavailable
            | Self::IncompleteSnapshot
            | Self::X11Unavailable
            | Self::WorkerUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        error_response(status, self.code(), self.to_string())
    }
}

fn error_response(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    #[derive(Serialize)]
    struct ErrorBody {
        error: ErrorDetail,
    }
    #[derive(Serialize)]
    struct ErrorDetail {
        code: &'static str,
        message: String,
    }
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorBody {
            error: ErrorDetail {
                code,
                message: message.into(),
            },
        }),
    )
        .into_response()
}
