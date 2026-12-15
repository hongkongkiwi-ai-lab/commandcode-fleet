use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::classify::{now_ms, parse_retry_after, FailureInfo};
use crate::config::{Account, Config};
use crate::pool::Pool;

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub pool: Arc<Pool>,
    pub client: reqwest::Client,
    accounts: Arc<HashMap<String, Account>>,
}

impl AppState {
    pub fn new(config: Config, pool: Arc<Pool>, client: reqwest::Client) -> Self {
        let accounts = Arc::new(config.account_map());
        AppState {
            config: Arc::new(config),
            pool,
            client,
            accounts,
        }
    }
}

pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/messages", post(messages))
        .route("/v1/responses", post(responses))
        .with_state(state)
}

fn json_response(status: StatusCode, value: Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({ "error": { "message": message } }))
}

fn buffered_response(status: StatusCode, headers: &HeaderMap, body: Bytes) -> Response {
    let mut builder = Response::builder().status(status);
    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        builder = builder.header(header::CONTENT_TYPE, content_type.clone());
    }
    if let Some(retry_after) = headers.get(header::RETRY_AFTER) {
        builder = builder.header(header::RETRY_AFTER, retry_after.clone());
    }
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn streaming_response(
    status: StatusCode,
    headers: &HeaderMap,
    stream: impl futures_util::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
) -> Response {
    let mapped = stream.map(|result| {
        result.map_err(|error| std::io::Error::new(std::io::ErrorKind::Other, error))
    });
    let mut builder = Response::builder().status(status);
    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        builder = builder.header(header::CONTENT_TYPE, content_type.clone());
    }
    builder
        .body(Body::from_stream(mapped))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn forward_headers(builder: reqwest::RequestBuilder, headers: &HeaderMap) -> reqwest::RequestBuilder {
    let mut next = builder;
    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        next = next.header(header::CONTENT_TYPE, content_type.clone());
    } else {
        next = next.header(header::CONTENT_TYPE, "application/json");
    }
    for name in ["anthropic-version", "anthropic-beta", "openai-beta", "accept"] {
        if let Some(value) = headers.get(name) {
            next = next.header(name, value.clone());
        }
    }
    next
}

fn retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_retry_after(value, now_ms()))
}

async fn proxy(state: AppState, request: Request, subpath: &'static str) -> Response {
    let headers = request.headers().clone();
    let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let model = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();

    let account_ids = state.config.account_ids();
    let ordered = state.pool.order_ids(&account_ids, &model);
    if ordered.is_empty() {
        return error_response(StatusCode::BAD_GATEWAY, "no Command Code account configured");
    }

    let mut last_response: Option<Response> = None;
    for account_id in ordered {
        let Some(account) = state.accounts.get(&account_id) else {
            continue;
        };
        let url = format!("{}/provider/v1/{subpath}", state.config.base_url);
        let builder = state.client.request(Method::POST, &url);
        let builder = forward_headers(builder, &headers)
            .bearer_auth(&account.api_key)
            .body(body.clone());
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let upstream_headers = response.headers().clone();
                if status.is_success() {
                    state.pool.record_success(&account_id);
                    return streaming_response(status, &upstream_headers, response.bytes_stream());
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
                    eprintln!(
                        "[proxy] account {account_id} failed ({}), rotating",
                        info.status
                    );
                    last_response = Some(buffered_response(status, &upstream_headers, upstream_body));
                    continue;
                }
                return buffered_response(status, &upstream_headers, upstream_body);
            }
            Err(error) => {
                eprintln!("[proxy] upstream transport error on {account_id}: {error}");
                let info = FailureInfo {
                    status: 502,
                    retry_after_ms: None,
                    body: error.to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &model, &info);
                last_response = Some(error_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream transport error: {error}"),
                ));
                if classification.is_some() {
                    continue;
                }
                return last_response
                    .take()
                    .unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "upstream error"));
            }
        }
    }
    last_response.unwrap_or_else(|| {
        error_response(
            StatusCode::BAD_GATEWAY,
            "no healthy Command Code account available",
        )
    })
}

async fn chat_completions(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "chat/completions").await
}

async fn messages(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "messages").await
}

async fn responses(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "responses").await
}

async fn models(State(state): State<AppState>) -> Response {
    let account_ids = state.config.account_ids();
    let ordered = state.pool.order_ids(&account_ids, "");
    if ordered.is_empty() {
        return error_response(StatusCode::BAD_GATEWAY, "no Command Code account configured");
    }
    let url = format!("{}/provider/v1/models", state.config.base_url);
    let mut last_response: Option<Response> = None;
    for account_id in ordered {
        let Some(account) = state.accounts.get(&account_id) else {
            continue;
        };
        let builder = state
            .client
            .request(Method::GET, &url)
            .bearer_auth(&account.api_key);
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let headers = response.headers().clone();
                let body = response.bytes().await.unwrap_or_default();
                if status.is_success() {
                    state.pool.record_success(&account_id);
                    return buffered_response(status, &headers, body);
                }
                let info = FailureInfo {
                    status: status.as_u16(),
                    retry_after_ms: retry_after_ms(&headers),
                    body: String::from_utf8_lossy(&body).to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, "", &info);
                if classification.is_some() {
                    last_response = Some(buffered_response(status, &headers, body));
                    continue;
                }
                return buffered_response(status, &headers, body);
            }
            Err(error) => {
                let info = FailureInfo {
                    status: 502,
                    retry_after_ms: None,
                    body: error.to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, "", &info);
                last_response = Some(error_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream transport error: {error}"),
                ));
                if classification.is_some() {
                    continue;
                }
                return last_response.unwrap_or_else(|| {
                    error_response(StatusCode::BAD_GATEWAY, "upstream error")
                });
            }
        }
    }
    last_response.unwrap_or_else(|| {
        error_response(
            StatusCode::BAD_GATEWAY,
            "no healthy Command Code account available",
        )
    })
}

async fn health(State(state): State<AppState>) -> Response {
    let accounts: Vec<(String, String)> = state
        .config
        .accounts
        .iter()
        .map(|account| (account.id.clone(), account.label.clone()))
        .collect();
    let statuses = state.pool.statuses(&accounts);
    Json(json!({
        "ok": true,
        "provider": "commandcode",
        "base_url": state.config.base_url,
        "accounts": statuses,
    }))
    .into_response()
}
