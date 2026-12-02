// SPDX-License-Identifier: MIT

use axum::{
    Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::{
    error::ReadError,
    model::{CurrentMessages, UiSnapshot},
    ui::UiService,
    wechat,
};

pub fn router(ui: UiService) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/wechat/ui-tree", get(ui_tree))
        .route("/v1/messages/current", get(current_messages))
        .with_state(ui)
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

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadOptions {
    limit: Option<usize>,
}

async fn current_messages(
    State(ui): State<UiService>,
    query: Result<Query<ReadOptions>, QueryRejection>,
) -> Result<Json<CurrentMessages>, ReadError> {
    let Query(options) = query.map_err(|_| ReadError::InvalidLimit)?;
    let limit = options.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ReadError::InvalidLimit);
    }
    let snapshot = ui.snapshot().await?;
    wechat::read_current(&snapshot, limit).map(Json)
}

impl IntoResponse for ReadError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::UnsupportedPlatform => StatusCode::NOT_IMPLEMENTED,
            Self::ProcessNotFound => StatusCode::NOT_FOUND,
            Self::AmbiguousProcesses
            | Self::WechatNotAccessible
            | Self::NoCurrentConversation
            | Self::AmbiguousConversation => StatusCode::CONFLICT,
            Self::CaptureTimedOut => StatusCode::GATEWAY_TIMEOUT,
            Self::InvalidLimit => StatusCode::BAD_REQUEST,
            Self::Busy => StatusCode::TOO_MANY_REQUESTS,
            Self::SessionUnavailable
            | Self::AccessibilityUnavailable
            | Self::IncompleteSnapshot
            | Self::WorkerUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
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
            Json(ErrorBody {
                error: ErrorDetail {
                    code: self.code(),
                    message: self.to_string(),
                },
            }),
        )
            .into_response()
    }
}
