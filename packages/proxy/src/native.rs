use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::response::Builder as ResponseBuilder;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::classify::FailureInfo;
use crate::config::Account;
use crate::http_body::decode_request_body;
use crate::server::{auth_middleware, json_response, retry_after_ms, AppState};
use crate::session::extract_session;
use crate::usage::UsageTapStream;

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutePolicy {
    /// Pooled sticky account selection with failover; usage is recorded.
    Generation,
    /// Account-scoped metadata; pinned to the current account, no rotation.
    Metadata,
    /// Auth/login routes; client credentials pass through untouched.
    Auth,
    /// Side-effect and telemetry routes; current account, never replayed.
    SideEffect,
    /// Everything else; current account, never replayed.
    Passthrough,
}

pub fn route_policy(_method: &str, path: &str) -> RoutePolicy {
    let lower = path.to_ascii_lowercase();
    if lower == "/auth"
        || lower.starts_with("/auth/")
        || lower.starts_with("/v1/auth")
        || lower.starts_with("/login")
        || lower.starts_with("/logout")
        || lower.starts_with("/callback")
        || lower.starts_with("/oauth")
    {
        return RoutePolicy::Auth;
    }
    if lower.starts_with("/v1/usage")
        || lower.starts_with("/v1/whoami")
        || lower.starts_with("/v1/billing")
        || lower.starts_with("/v1/ads")
        || lower.starts_with("/v1/wrapped")
        || lower.starts_with("/v1/namespaces")
        || lower.starts_with("/v1/notices")
        || lower.starts_with("/provider/v1/models")
        || lower.starts_with("/provider/v1/notices")
    {
        return RoutePolicy::Metadata;
    }
    if lower.starts_with("/v1/share")
        || lower.starts_with("/v1/fingerprint")
        || lower.starts_with("/v1/lifecycle-events")
        || lower.starts_with("/v1/telemetry")
        || lower.starts_with("/v1/taste")
        || lower.starts_with("/v1/artifacts")
        || lower.starts_with("/v1/sandbox")
        || lower.starts_with("/v1/web-search")
        || lower.starts_with("/v1/web-fetch")
    {
        return RoutePolicy::SideEffect;
    }
    if lower.starts_with("/alpha/generate")
        || lower.starts_with("/v1/generate")
        || lower.starts_with("/v1/agent/generate")
        || lower.starts_with("/v1/messages")
        || lower.starts_with("/v1/openai")
        || lower.starts_with("/provider/v1/chat/completions")
        || lower.starts_with("/provider/v1/messages")
        || lower.starts_with("/provider/v1/responses")
        || lower.starts_with("/provider/v1/systemone")
    {
        return RoutePolicy::Generation;
    }
    RoutePolicy::Passthrough
}

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
            | "accept-encoding"
            | "x-proxy-token"
    )
}

fn is_credential_header(name: &str) -> bool {
    matches!(
        name,
        "authorization"
            | "x-api-key"
            | "api-key"
            | "x-goog-api-key"
            | "anthropic-api-key"
            | "x-stainless-api-key"
            | "cookie"
    )
}

fn skip_response_header(name: &str) -> bool {
    matches!(
        name,
        "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "upgrade"
    )
}

fn apply_request_headers(
    mut builder: reqwest::RequestBuilder,
    headers: &HeaderMap,
    account: Option<&Account>,
) -> reqwest::RequestBuilder {
    for (name, value) in headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop(&lower) {
            continue;
        }
        if account.is_some() && is_credential_header(&lower) {
            continue;
        }
        builder = builder.header(name.clone(), value.clone());
    }
    if let Some(account) = account {
        builder = builder.bearer_auth(account.resolve_key());
    }
    builder
}

fn with_body(builder: reqwest::RequestBuilder, method: &Method, body: Bytes) -> reqwest::RequestBuilder {
    if body.is_empty() && (*method == Method::GET || *method == Method::HEAD) {
        builder
    } else {
        builder.body(body)
    }
}

fn response_builder(status: StatusCode, headers: &HeaderMap, keep_set_cookie: bool) -> ResponseBuilder {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if skip_response_header(&lower) || (!keep_set_cookie && lower == "set-cookie") {
            continue;
        }
        builder = builder.header(name.clone(), value.clone());
    }
    builder
}

fn forward_stream(
    status: StatusCode,
    headers: &HeaderMap,
    keep_set_cookie: bool,
    stream: impl futures_util::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
) -> Response {
    let mapped = stream.map(|result| result.map_err(std::io::Error::other));
    response_builder(status, headers, keep_set_cookie)
        .body(Body::from_stream(mapped))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn forward_buffered(status: StatusCode, headers: &HeaderMap, keep_set_cookie: bool, body: Bytes) -> Response {
    response_builder(status, headers, keep_set_cookie)
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn extract_model(body: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    value
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/params/model").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

fn native_error(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({"error": {"message": message}}))
}

pub fn app(state: AppState) -> Router {
    let auth_state = state.clone();
    Router::new()
        .route("/__proxy/healthz", get(health))
        .fallback(handle)
        .layer(middleware::from_fn_with_state(auth_state, auth_middleware))
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Response {
    Json(json!({
        "ok": true,
        "mode": "native",
        "base_url": state.config().base_url,
        "features": state.config().features,
    }))
    .into_response()
}

async fn handle(State(state): State<AppState>, request: Request) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let path_and_query = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| path.clone());
    let headers = request.headers().clone();
    let policy = route_policy(method.as_str(), &path);
    if state.config().native_audit {
        eprintln!("[native-audit] {} {} -> {:?}", method.as_str(), path, policy);
    }
    let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return native_error(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let decoded_body = decode_request_body(&headers, &body).unwrap_or_else(|_| body.to_vec());
    let url = format!(
        "{}{}",
        state.config().base_url,
        if path_and_query.starts_with('/') {
            path_and_query.clone()
        } else {
            format!("/{path_and_query}")
        }
    );

    if policy == RoutePolicy::Auth {
        let builder = state.client.request(method.clone(), &url);
        let builder = apply_request_headers(builder, &headers, None);
        let builder = with_body(builder, &method, body);
        return match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let upstream_headers = response.headers().clone();
                forward_stream(status, &upstream_headers, true, response.bytes_stream())
            }
            Err(error) => native_error(StatusCode::BAD_GATEWAY, &format!("upstream transport error: {error}")),
        };
    }

    let account_ids = state.config().account_ids();
    if account_ids.is_empty() {
        return native_error(StatusCode::BAD_GATEWAY, "no Command Code account configured");
    }

    if policy == RoutePolicy::Generation {
        let model = extract_model(&decoded_body);
        let session = extract_session(&headers, &decoded_body);
        let mut headers = headers;
        headers.remove(crate::session::UPSTREAM_SESSION_HEADER);
        let upstream_session = crate::session::upstream_session_id(session.as_deref());
        let generation_accounts = state.config().account_ids_for_model(&model);
        let ordered = state
            .pool
            .order_ids_with_session(&generation_accounts, &model, session.as_deref());
        if ordered.is_empty() {
            return native_error(
                StatusCode::BAD_GATEWAY,
                "no Command Code account available for this model",
            );
        }
        let mut last_response: Option<Response> = None;
        for account_id in ordered {
            let Some(account) = state.account(&account_id) else {
                continue;
            };
            let builder = state.client.request(method.clone(), &url);
            let builder = apply_request_headers(builder, &headers, Some(&account));
            let builder = builder.header(crate::session::UPSTREAM_SESSION_HEADER, &upstream_session);
            let builder = with_body(builder, &method, body.clone());
            match builder.send().await {
                Ok(response) => {
                    let status = response.status();
                    let upstream_headers = response.headers().clone();
                    if status.is_success() {
                        let raw = Box::pin(response.bytes_stream()) as crate::stream_guard::BoxByteStream;
                        let stream = match crate::stream_guard::peek_stream(raw).await {
                            Ok(stream) => stream,
                            Err(error) => {
                                let info = FailureInfo {
                                    status: error.status,
                                    retry_after_ms: None,
                                    body: error.message.clone(),
                                    message: None,
                                };
                                let classification = state.pool.record_failure(&account_id, &model, &info);
                                let status_code = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
                                let message = crate::classify::redact_message(&error.message);
                                if classification.is_some() {
                                    eprintln!(
                                        "[native] account {account_id} stream error ({}), rotating",
                                        error.status
                                    );
                                    last_response = Some(native_error(status_code, &message));
                                    continue;
                                }
                                return native_error(status_code, &message);
                            }
                        };
                        state.pool.record_success_with_session(&account_id, session.as_deref());
                        if state.config().features.usage {
                            let tapped = UsageTapStream::new(stream, Some(state.pool.clone()), account_id.clone())
                                .with_context(model.clone(), "native");
                            return forward_stream(status, &upstream_headers, false, tapped);
                        }
                        return forward_stream(status, &upstream_headers, false, stream);
                    }
                    let retry_after = retry_after_ms(&upstream_headers);
                    let upstream_body = response.bytes().await.unwrap_or_default();
                    let info = FailureInfo {
                        status: status.as_u16(),
                        retry_after_ms: retry_after,
                        body: String::from_utf8_lossy(&upstream_body).to_string(),
                        message: None,
                    };
                    let classification = state.pool.record_failure(&account_id, &model, &info);
                    if classification.is_some() {
                        eprintln!("[native] account {account_id} failed ({}), rotating", info.status);
                        last_response = Some(forward_buffered(status, &upstream_headers, false, upstream_body));
                        continue;
                    }
                    return forward_buffered(status, &upstream_headers, false, upstream_body);
                }
                Err(error) => {
                    eprintln!("[native] upstream transport error on {account_id}: {error}");
                    let info = FailureInfo {
                        status: 502,
                        retry_after_ms: None,
                        body: error.to_string(),
                        message: None,
                    };
                    let classification = state.pool.record_failure(&account_id, &model, &info);
                    last_response = Some(native_error(
                        StatusCode::BAD_GATEWAY,
                        &format!("upstream transport error: {error}"),
                    ));
                    if classification.is_some() {
                        continue;
                    }
                    return last_response
                        .take()
                        .unwrap_or_else(|| native_error(StatusCode::BAD_GATEWAY, "upstream error"));
                }
            }
        }
        return last_response
            .unwrap_or_else(|| native_error(StatusCode::BAD_GATEWAY, "no healthy Command Code account available"));
    }

    let Some(account_id) = state.pool.order_ids(&account_ids, "").into_iter().next() else {
        return native_error(StatusCode::BAD_GATEWAY, "no Command Code account configured");
    };
    let Some(account) = state.account(&account_id) else {
        return native_error(StatusCode::BAD_GATEWAY, "selected account is unavailable");
    };
    let builder = state.client.request(method.clone(), &url);
    let builder = apply_request_headers(builder, &headers, Some(&account));
    let builder = with_body(builder, &method, body);
    match builder.send().await {
        Ok(response) => {
            let status = response.status();
            let upstream_headers = response.headers().clone();
            forward_stream(status, &upstream_headers, false, response.bytes_stream())
        }
        Err(error) => native_error(StatusCode::BAD_GATEWAY, &format!("upstream transport error: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_native_routes() {
        assert_eq!(route_policy("POST", "/alpha/generate"), RoutePolicy::Generation);
        assert_eq!(
            route_policy("POST", "/provider/v1/chat/completions"),
            RoutePolicy::Generation
        );
        assert_eq!(route_policy("GET", "/v1/usage/summary"), RoutePolicy::Metadata);
        assert_eq!(route_policy("POST", "/auth/cli"), RoutePolicy::Auth);
        assert_eq!(route_policy("POST", "/v1/share/create"), RoutePolicy::SideEffect);
        assert_eq!(route_policy("GET", "/v1/namespaces"), RoutePolicy::Metadata);
        assert_eq!(route_policy("POST", "/provider/v1/systemone"), RoutePolicy::Generation);
        assert_eq!(route_policy("GET", "/v1/unknown"), RoutePolicy::Passthrough);
    }
}
