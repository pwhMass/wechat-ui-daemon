// SPDX-License-Identifier: MIT
//! Finite manifest-driven acceptance only. Every case has a persistent one-use marker.
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fs::OpenOptions,
    path::PathBuf,
    sync::Arc,
};
use wechat_ui_daemon::{
    http,
    ui::{UiConfig, UiService},
    wechat::{ConversationTarget, ReadRequest},
};

#[derive(Deserialize)]
struct Manifest {
    run_id: String,
    #[serde(default)]
    read_targets: HashMap<String, ConversationTarget>,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    id: String,
    method: String,
    path: String,
    body: Vec<u8>,
}
struct Guard {
    manifest: Manifest,
    markers: PathBuf,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && ![".", ".."].contains(&value)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn valid_read_targets(targets: &HashMap<String, ConversationTarget>) -> bool {
    targets.iter().all(|(alias, target)| {
        ["team", "friend", "group"].contains(&alias.as_str())
            && matches!(target, ConversationTarget::Name { .. })
            && ReadRequest {
                target: target.clone(),
                limit: 1,
            }
            .validate()
            .is_ok()
    })
}

fn allowed(case: &Case, read_targets: &HashMap<String, ConversationTarget>) -> bool {
    let path = case.path.split('?').next().unwrap_or("");
    match (case.method.as_str(), path) {
        ("GET", "/v1/messages/current" | "/v1/wechat/login/status" | "/v1/wechat/ui-tree") => {
            case.body.is_empty()
        }
        ("POST", "/v1/messages/send-image" | "/v1/messages/send-file") => {
            case.path.split_once('?').is_some_and(|(_, q)| {
                let parts: Vec<_> = q.split('&').collect();
                parts.contains(&"kind=file_transfer")
                    && !parts.iter().any(|p| p.starts_with("name="))
            })
        }
        ("POST", "/v1/messages/read" | "/v1/messages/send" | "/v1/messages/draft") => {
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&case.body) else {
                return false;
            };
            if value == serde_json::json!({}) {
                return path == "/v1/messages/send";
            }
            let Ok(target) = serde_json::from_value::<ConversationTarget>(value["target"].clone())
            else {
                return false;
            };
            matches!(target, ConversationTarget::FileTransfer {})
                || (path == "/v1/messages/read"
                    && read_targets.values().any(|allowed| allowed == &target))
        }
        _ => false,
    }
}

async fn restrict(State(guard): State<Arc<Guard>>, request: Request, next: Next) -> Response {
    if request.method() == Method::GET && request.uri().path() == "/health" {
        return next.run(request).await;
    }
    if request
        .headers()
        .get("x-bench-run-id")
        .and_then(|v| v.to_str().ok())
        != Some(guard.manifest.run_id.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let case_id = request
        .headers()
        .get("x-bench-case-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let Some(case) = guard
        .manifest
        .cases
        .iter()
        .find(|c| Some(c.id.as_str()) == case_id.as_deref())
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if request.method().as_str() != case.method || request.uri().to_string() != case.path {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, 16384).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if bytes.as_ref() != case.body {
        return StatusCode::FORBIDDEN.into_response();
    }
    if OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(guard.markers.join(format!("{}.attempt", case.id)))
        .is_err()
    {
        return StatusCode::CONFLICT.into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            "info,wechat_ui_daemon::telemetry=debug,wechat_ui_daemon::telemetry::dbus=trace",
        )
        .init();
    let path = std::env::var("WECHAT_MIXED_MANIFEST")?;
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut ids = HashSet::new();
    if !identifier(&manifest.run_id)
        || !valid_read_targets(&manifest.read_targets)
        || manifest.cases.len() > 128
        || manifest.cases.iter().any(|c| {
            !identifier(&c.id)
                || !ids.insert(&c.id)
                || c.body.len() > 16384
                || !allowed(c, &manifest.read_targets)
        })
    {
        return Err("unsupported acceptance manifest".into());
    }
    let markers = PathBuf::from(std::env::var("WECHAT_MIXED_MARKERS")?);
    if !markers.is_absolute() {
        return Err("absolute marker directory required".into());
    }
    std::fs::create_dir_all(&markers)?;
    let config = UiConfig::from_env()?;
    if config.pid.is_none() {
        return Err("WECHAT_UI_PID is required".into());
    }
    let app = http::mixed_diagnostic_router(UiService::start(config)).layer(
        middleware::from_fn_with_state(Arc::new(Guard { manifest, markers }), restrict),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:18708").await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn declared_names_are_read_only_and_chat_type_must_match() {
        let target =
            serde_json::json!({"kind":"name", "name":"synthetic contact", "chat_type":"contact"});
        let targets = HashMap::from([(
            "friend".into(),
            serde_json::from_value(target.clone()).unwrap(),
        )]);
        assert!(valid_read_targets(&targets));
        let case = |path: &str, target: serde_json::Value| Case {
            id: "synthetic".into(),
            method: "POST".into(),
            path: path.into(),
            body: serde_json::to_vec(&serde_json::json!({"target": target, "text":"synthetic"}))
                .unwrap(),
        };
        assert!(allowed(
            &case("/v1/messages/read", target.clone()),
            &targets
        ));
        assert!(!allowed(
            &case("/v1/messages/read", target.clone()),
            &HashMap::new()
        ));
        for path in ["/v1/messages/send", "/v1/messages/draft"] {
            assert!(!allowed(&case(path, target.clone()), &targets));
        }
        let other_type =
            serde_json::json!({"kind":"name", "name":"synthetic contact", "chat_type":"group"});
        assert!(!allowed(&case("/v1/messages/read", other_type), &targets));
        let invalid = HashMap::from([("unknown".into(), targets["friend"].clone())]);
        assert!(!valid_read_targets(&invalid));
    }

    #[test]
    fn sends_to_other_chats_and_unrelated_routes_are_never_admitted() {
        let targets = HashMap::new();
        let case = |method: &str, path: &str, value: serde_json::Value| Case {
            id: "synthetic".into(),
            method: method.into(),
            path: path.into(),
            body: serde_json::to_vec(&value).unwrap(),
        };
        assert!(!allowed(
            &case(
                "POST",
                "/v1/messages/send",
                serde_json::json!({"target":{"kind":"name","name":"微信团队"},"text":"synthetic"})
            ),
            &targets
        ));
        assert!(!allowed(
            &case("POST", "/v1/wechat/login/start", serde_json::json!({})),
            &targets
        ));
        assert!(!identifier("../escape"));
        assert!(allowed(
            &case(
                "POST",
                "/v1/messages/send",
                serde_json::json!({"target":{"kind":"file_transfer"},"text":"synthetic"})
            ),
            &targets
        ));
    }

    #[tokio::test]
    async fn changed_payloads_do_not_consume_a_case_and_exact_requests_run_only_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tower::ServiceExt;
        let folder = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let guard = Arc::new(Guard {
            manifest: Manifest {
                run_id: "synthetic".into(),
                read_targets: HashMap::new(),
                cases: vec![Case {
                    id: "one".into(),
                    method: "POST".into(),
                    path: "/v1/messages/send".into(),
                    body: b"expected".to_vec(),
                }],
            },
            markers: folder.path().to_owned(),
        });
        let app = axum::Router::new()
            .route(
                "/v1/messages/send",
                axum::routing::post(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::OK }
                }),
            )
            .layer(middleware::from_fn_with_state(guard, restrict));
        for (body, status) in [
            ("changed", StatusCode::FORBIDDEN),
            ("expected", StatusCode::OK),
            ("expected", StatusCode::CONFLICT),
        ] {
            let request = axum::http::Request::post("/v1/messages/send")
                .header("x-bench-run-id", "synthetic")
                .header("x-bench-case-id", "one")
                .body(Body::from(body))
                .unwrap();
            assert_eq!(app.clone().oneshot(request).await.unwrap().status(), status);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
