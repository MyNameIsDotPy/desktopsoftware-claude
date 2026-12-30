// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The HTTP side: the axum router, the guards in front of the MCP service,
//! and the disconnect guard that cancels a call when its client goes away.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;
use tower_http::limit::RequestBodyLimitLayer;

use super::auth::{Session, TokenAuth};
use super::handler::McpHandler;
use super::{MAX_BODY_BYTES, MCP_PATH, PolicySource};
use crate::engine::Engine;

/// What the guards hand the MCP handler, in the request's extensions.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    /// The token's session.
    pub session: Session,
    /// Set when the client disconnects (the response is dropped before it
    /// was read to the end), the handler stops waiting, or the token is
    /// revoked.
    pub cancel: Arc<AtomicBool>,
    /// Tells whether the request's token is still valid.
    pub token: TokenCheck,
}

/// The request's bearer token and the [`TokenAuth`] that resolved it, so a
/// call in flight can notice that its token was revoked (ADR-002 "As
/// built"). The token never shows in `Debug` output or logs.
#[derive(Clone)]
pub(crate) struct TokenCheck {
    auth: Arc<dyn TokenAuth>,
    token: Arc<str>,
}

impl TokenCheck {
    /// Whether the token no longer resolves (revoked or rotated).
    pub fn revoked(&self) -> bool {
        self.auth.resolve(&self.token).is_none()
    }
}

impl std::fmt::Debug for TokenCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenCheck(<redacted>)")
    }
}

/// Sets the flag when dropped.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct Guards {
    port: u16,
    auth: Arc<dyn TokenAuth>,
}

/// The router: `/mcp` only, behind the body limit and the guards.
pub(crate) fn router(
    port: u16,
    engine: Arc<Engine>,
    auth: Arc<dyn TokenAuth>,
    policy: Arc<dyn PolicySource>,
    shutdown: CancellationToken,
) -> Router {
    let mut config = StreamableHttpServerConfig::default();
    config.cancellation_token = shutdown;
    config.allowed_hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    config.max_request_body_bytes = MAX_BODY_BYTES;
    let handler = McpHandler::new(engine, policy);
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new()
        .route_service(MCP_PATH, service)
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(Guards { port, auth }, guard))
        // Outermost: refuse a large body before reading it.
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
}

/// Host and Origin, then the token, then the content type.
async fn guard(State(guards): State<Guards>, mut request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !host_allowed(headers, guards.port) || !origin_allowed(headers, guards.port) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let token = bearer(headers);
    let Some((session, token)) =
        token.and_then(|token| guards.auth.resolve(token).map(|session| (session, token)))
    else {
        // One answer for a missing, malformed, unknown or revoked token.
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
        )
            .into_response();
    };
    if request.method() == Method::POST && !is_json(headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let token = TokenCheck {
        auth: guards.auth.clone(),
        token: Arc::from(token),
    };
    request.extensions_mut().insert(Caller {
        session,
        cancel: cancel.clone(),
        token,
    });
    // Dropped with this future (client gone before the answer) or with the
    // response body (client gone while it streams, or the answer read).
    let on_drop = SetOnDrop(cancel);
    let response = next.run(request).await;
    let (parts, body) = response.into_parts();
    let stream = body.into_data_stream().map(move |chunk| {
        let _keep = &on_drop;
        chunk
    });
    Response::from_parts(parts, Body::from_stream(stream))
}

/// `Host` is `127.0.0.1:<port>` or `localhost:<port>`.
fn host_allowed(headers: &HeaderMap, port: u16) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

/// No `Origin`, or `http://127.0.0.1:<port>` / `http://localhost:<port>`.
fn origin_allowed(headers: &HeaderMap, port: u16) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let origin = origin.to_ascii_lowercase();
    origin == format!("http://127.0.0.1:{port}") || origin == format!("http://localhost:{port}")
}

/// The token of `Authorization: Bearer <token>`.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// `Content-Type: application/json` (with or without parameters).
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name.clone(), HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn host_must_be_loopback_with_the_port() {
        assert!(host_allowed(
            &headers(&[(header::HOST, "127.0.0.1:5000")]),
            5000
        ));
        assert!(host_allowed(
            &headers(&[(header::HOST, "LOCALHOST:5000")]),
            5000
        ));
        assert!(!host_allowed(
            &headers(&[(header::HOST, "127.0.0.1:5001")]),
            5000
        ));
        assert!(!host_allowed(
            &headers(&[(header::HOST, "evil.example:5000")]),
            5000
        ));
        assert!(!host_allowed(
            &headers(&[(header::HOST, "127.0.0.1")]),
            5000
        ));
        assert!(!host_allowed(&headers(&[]), 5000));
    }

    #[test]
    fn origin_is_optional_but_must_be_loopback() {
        assert!(origin_allowed(&headers(&[]), 5000));
        assert!(origin_allowed(
            &headers(&[(header::ORIGIN, "http://localhost:5000")]),
            5000
        ));
        assert!(!origin_allowed(
            &headers(&[(header::ORIGIN, "https://localhost:5000")]),
            5000
        ));
        assert!(!origin_allowed(
            &headers(&[(header::ORIGIN, "http://evil.example")]),
            5000
        ));
        assert!(!origin_allowed(&headers(&[(header::ORIGIN, "null")]), 5000));
    }

    #[test]
    fn bearer_tokens_are_parsed_strictly() {
        let get = |v: &str| bearer(&headers(&[(header::AUTHORIZATION, v)])).map(str::to_string);
        assert_eq!(get("Bearer abc"), Some("abc".into()));
        assert_eq!(get("bearer abc"), Some("abc".into()));
        assert_eq!(get("Basic abc"), None);
        assert_eq!(get("Bearer "), None);
        assert_eq!(get("Bearerabc"), None);
    }

    #[test]
    fn json_content_type() {
        assert!(is_json(&headers(&[(
            header::CONTENT_TYPE,
            "application/json"
        )])));
        assert!(is_json(&headers(&[(
            header::CONTENT_TYPE,
            "application/json; charset=utf-8"
        )])));
        assert!(!is_json(&headers(&[(header::CONTENT_TYPE, "text/plain")])));
        assert!(!is_json(&headers(&[])));
    }
}
