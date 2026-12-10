// SPDX-License-Identifier: MIT

use std::{collections::HashSet, io, sync::Arc};

use axum::{
    Router,
    extract::{MatchedPath, Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Read,
    Send,
    Admin,
}

#[derive(Clone)]
pub(crate) struct Keys(Arc<[([u8; 32], Scope)]>);

impl Keys {
    pub(crate) fn parse(contents: &str) -> io::Result<Self> {
        let mut entries = Vec::new();
        let mut names = HashSet::new();
        let mut digests = HashSet::new();
        for line in contents.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            let [name, scope, encoded] = fields.as_slice() else {
                return Err(invalid());
            };
            let scope = match *scope {
                "read" => Scope::Read,
                "send" => Scope::Send,
                "admin" => Scope::Admin,
                _ => return Err(invalid()),
            };
            let mut digest = [0; 32];
            hex::decode_to_slice(encoded, &mut digest).map_err(|_| invalid())?;
            if !names.insert(*name) || !digests.insert(digest) {
                return Err(invalid());
            }
            entries.push((digest, scope));
        }
        if entries.is_empty() {
            return Err(invalid());
        }
        Ok(Self(entries.into()))
    }

    pub(crate) fn protect(self, router: Router) -> Router {
        router.route_layer(middleware::from_fn_with_state(self, authorize))
    }

    fn scope(&self, request: &Request) -> Option<Scope> {
        let mut values = request.headers().get_all(header::AUTHORIZATION).iter();
        let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
        if values.next().is_some()
            || !scheme.eq_ignore_ascii_case("bearer")
            || token.len() != 64
            || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.0
            .iter()
            .find(|(candidate, _)| bool::from(candidate.ct_eq(&digest)))
            .map(|(_, scope)| *scope)
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid /etc/wechat-ui-daemon/api-keys; expected unique entries with name, scope and SHA-256 digest",
    )
}

async fn authorize(State(keys): State<Keys>, request: Request, next: Next) -> Response {
    let Some(scope) = keys.scope(&request) else {
        let mut response = super::error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "a valid API key is required",
        );
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
        return response;
    };
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    // 新路由默认要求管理员权限，只有明确列出的业务操作可用范围较小的 Key。
    let required = match (request.method(), route) {
        (&Method::POST, Some("/v1/messages/read")) => Scope::Read,
        (
            &Method::POST,
            Some("/v1/messages/send" | "/v1/messages/send-image" | "/v1/messages/send-file"),
        ) => Scope::Send,
        _ => Scope::Admin,
    };
    if scope != Scope::Admin && scope != required {
        return super::error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "the API key does not grant access to this operation",
        );
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        routing::{get, post},
    };
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn rejects_before_handlers_and_limits_keys_by_route() {
        let admin = "a".repeat(64);
        let reader = "b".repeat(64);
        let sender = "c".repeat(64);
        let keys = Keys::parse(&format!(
            "owner admin {:x}\nreader read {:x}\nsender send {:x}",
            Sha256::digest(&admin),
            Sha256::digest(&reader),
            Sha256::digest(&sender),
        ))
        .unwrap();
        let app = keys.protect(
            Router::new()
                .route(
                    "/v1/messages/read",
                    post(|body: String| async move {
                        assert_eq!(body, "ok");
                    }),
                )
                .route("/v1/messages/send-file", post(|| async {}))
                .route("/v1/runtime", get(|| async {})),
        );
        for (path, method, key, expected) in [
            (
                "/v1/messages/read",
                Method::POST,
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "/v1/messages/read",
                Method::POST,
                Some("bad"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "/v1/messages/read",
                Method::POST,
                Some(reader.as_str()),
                StatusCode::OK,
            ),
            (
                "/v1/messages/read",
                Method::POST,
                Some(sender.as_str()),
                StatusCode::FORBIDDEN,
            ),
            (
                "/v1/messages/send-file",
                Method::POST,
                Some(reader.as_str()),
                StatusCode::FORBIDDEN,
            ),
            (
                "/v1/messages/send-file",
                Method::POST,
                Some(sender.as_str()),
                StatusCode::OK,
            ),
            (
                "/v1/runtime",
                Method::GET,
                Some(reader.as_str()),
                StatusCode::FORBIDDEN,
            ),
            (
                "/v1/runtime",
                Method::GET,
                Some(admin.as_str()),
                StatusCode::OK,
            ),
        ] {
            let mut request = Request::builder().method(method).uri(path);
            if let Some(key) = key {
                request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
            }
            let body = if expected == StatusCode::OK {
                Body::from("ok")
            } else {
                Body::from(vec![0xff])
            };
            let response = app
                .clone()
                .oneshot(request.body(body).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::UNAUTHORIZED {
                assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
            }
        }
    }
}
