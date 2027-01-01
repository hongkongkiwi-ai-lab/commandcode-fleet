use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::body::{to_bytes, Body};
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::classify::{now_ms, parse_retry_after, FailureInfo};
use crate::config::{Account, Config};
use crate::http_body::decode_request_body;
use crate::pool::Pool;
use crate::session::extract_session;
use crate::usage::{record_usage_body_event, UsageTapStream};
use crate::{gemini, ollama};

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;

const DASHBOARD_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>commandcode-fleet</title>
<style>
  :root { color-scheme: dark; }
  body { margin: 0; padding: 2rem; background: #0f1115; color: #e6e8ee; font: 14px/1.5 ui-monospace, SFMono-Regular, Menlo, monospace; }
  h1 { font-size: 1.25rem; margin: 0 0 1rem; }
  h2 { font-size: 1rem; margin: 1.5rem 0 .5rem; color: #9aa3b2; }
  table { border-collapse: collapse; width: 100%; max-width: 60rem; }
  th, td { text-align: left; padding: .4rem .6rem; border-bottom: 1px solid #242a34; }
  th { color: #9aa3b2; font-weight: 500; }
  .pill { display: inline-block; padding: .05rem .4rem; border-radius: 999px; background: #1a2230; color: #7dd3fc; margin-right: .25rem; }
  .muted { color: #7b8494; }
  .ok { color: #6ee7b7; } .bad { color: #fca5a5; }
  button { background: #1a2230; color: #e6e8ee; border: 1px solid #313a48; border-radius: .35rem; padding: .35rem .7rem; cursor: pointer; }
</style>
</head>
<body>
<h1>commandcode-fleet</h1>
<div id="summary" class="muted">loading…</div>
<h2>Features</h2>
<div id="features"></div>
<h2>Accounts</h2>
<table><thead><tr><th>Account</th><th>Status</th><th>Requests</th><th>Input</th><th>Output</th><th>Cache</th><th>Reasoning</th><th>Actions</th></tr></thead><tbody id="accounts"></tbody></table>
<h2>Usage</h2>
<div id="usage" class="muted"></div>
<div style="margin-top:1rem"><button onclick="load()">Refresh</button></div>
<script>
async function load() {
  const summary = document.getElementById('summary');
  let health = null, usage = null;
  try { health = await (await fetch('/healthz')).json(); } catch (e) {}
  const token = new URLSearchParams(location.search).get('token');
  const usageUrl = token ? '/usage?token=' + encodeURIComponent(token) : '/usage';
  try { const r = await fetch(usageUrl); if (r.ok) usage = await r.json(); } catch (e) {}
  if (!health) { summary.textContent = 'proxy unreachable'; return; }
  summary.innerHTML = 'ok ' + (health.base_url || '') + (usage ? ' — total input ' + (usage.totals?.input_tokens ?? 0) + ' / output ' + (usage.totals?.output_tokens ?? 0) : '');
  const features = document.getElementById('features');
  features.textContent = '';
  for (const [name, on] of Object.entries(health.features || {})) {
    const span = document.createElement('span');
    span.className = 'pill';
    span.textContent = name + ':' + (on ? 'on' : 'off');
    features.appendChild(span);
  }
  const tbody = document.getElementById('accounts');
  tbody.textContent = '';
  const byId = new Map((usage?.accounts || []).map(a => [a.id, a]));
  for (const account of health.accounts || []) {
    const u = byId.get(account.id)?.usage || {};
    const tr = document.createElement('tr');
    const cells = [
      (account.label || account.id) + (account.current ? ' (current)' : ''),
      (account.healthy ? 'healthy' : (account.disabled ? 'disabled' : (account.reason || 'blocked'))) + (account.until_ms ? ' — ' + new Date(account.until_ms).toLocaleString() : '') + (account.blocked_models?.length ? ' — blocked models: ' + account.blocked_models.join(', ') : ''),
      u.requests ?? 0, u.input_tokens ?? 0, u.output_tokens ?? 0, u.cache_read_tokens ?? 0, u.reasoning_tokens ?? 0
    ];
    for (const value of cells) {
      const td = document.createElement('td');
      td.textContent = String(value);
      if (typeof value === 'string' && value !== '' && !account.healthy) td.className = 'bad';
      tr.appendChild(td);
    }
    const actions = document.createElement('td');
    for (const action of ['use', 'enable', 'disable', 'reset']) {
      const button = document.createElement('button');
      button.textContent = action;
      button.style.marginRight = '.25rem';
      button.onclick = async () => {
        const headers = token ? { 'x-proxy-token': token } : {};
        await fetch('/api/accounts/' + encodeURIComponent(account.id) + '/' + action, { method: 'POST', headers });
        load();
      };
      actions.appendChild(button);
    }
    tr.appendChild(actions);
    tbody.appendChild(tr);
  }
  document.getElementById('usage').textContent = usage ? 'totals: ' + JSON.stringify(usage.totals) : 'usage feature disabled or no data';
}
load();
</script>
</body>
</html>"#;

#[derive(Clone)]
pub struct AppState {
    config: Arc<RwLock<Arc<Config>>>,
    pub pool: Arc<Pool>,
    pub client: reqwest::Client,
    accounts: Arc<RwLock<HashMap<String, Account>>>,
    config_path: Arc<RwLock<Option<PathBuf>>>,
}

impl AppState {
    pub fn new(config: Config, pool: Arc<Pool>, client: reqwest::Client) -> Self {
        let accounts = config.account_map();
        AppState {
            config: Arc::new(RwLock::new(Arc::new(config))),
            pool,
            client,
            accounts: Arc::new(RwLock::new(accounts)),
            config_path: Arc::new(RwLock::new(None)),
        }
    }

    pub fn with_config_path(self, path: Option<PathBuf>) -> Self {
        *self.config_path.write().unwrap_or_else(|poison| poison.into_inner()) = path;
        self
    }

    pub fn config(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    pub fn account(&self, id: &str) -> Option<Account> {
        self.accounts
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(id)
            .cloned()
    }

    pub fn reload(&self) -> Result<(), String> {
        let path = self
            .config_path
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let new = Config::load(path.as_deref())?;
        let old = self.config();
        if old.host != new.host
            || old.port != new.port
            || old.native_host != new.native_host
            || old.native_port != new.native_port
            || old.mitm_host != new.mitm_host
            || old.mitm_port != new.mitm_port
        {
            return Err("listen host/port changes require a restart".to_string());
        }
        if old.features != new.features {
            return Err("feature changes require a restart".to_string());
        }
        if new.events_log {
            self.pool.enable_events();
        } else {
            self.pool.disable_events();
        }
        self.pool.set_events_max_bytes(new.events_max_bytes);
        *self.accounts.write().unwrap_or_else(|poison| poison.into_inner()) = new.account_map();
        *self.config.write().unwrap_or_else(|poison| poison.into_inner()) = Arc::new(new);
        Ok(())
    }
}

pub fn app(state: AppState) -> Router {
    let features = state.config().features.clone();
    let mut router = Router::new()
        .route("/", get(dashboard))
        .route("/healthz", get(health))
        .route("/metrics", get(metrics))
        .route("/api/status", get(health))
        .route("/api/accounts", get(api_accounts))
        .route("/api/usage", get(usage))
        .route("/api/accounts/reset", post(admin_reset_all))
        .route("/api/accounts/{id}/use", post(admin_use))
        .route("/api/accounts/{id}/enable", post(admin_enable))
        .route("/api/accounts/{id}/disable", post(admin_disable))
        .route("/api/accounts/{id}/reset", post(admin_reset_one))
        .route("/api/reload", post(admin_reload));
    if features.usage {
        router = router.route("/usage", get(usage));
    }
    if features.openai {
        router = router
            .route("/v1/chat/completions", post(chat_completions))
            .route("/v1/embeddings", post(embeddings))
            .route("/v1/responses", post(responses))
            .route("/v1/models", get(models))
            .route("/v1/models/{*rest}", get(model));
    }
    if features.anthropic {
        router = router
            .route("/v1/messages", post(messages))
            .route("/v1/messages/count_tokens", post(message_count_tokens));
    }
    if features.gemini {
        router = router
            .route("/v1beta/models", get(gemini::models))
            .route("/v1beta/models/{*rest}", post(gemini::generate));
    }
    if features.ollama {
        router = router
            .route("/api/chat", post(ollama::chat))
            .route("/api/generate", post(ollama::generate))
            .route("/api/embed", post(ollama::embed))
            .route("/api/embeddings", post(ollama::legacy_embeddings))
            .route("/api/show", post(ollama::show))
            .route("/api/tags", get(ollama::tags))
            .route("/api/version", get(ollama::version));
    }
    let auth_state = state.clone();
    router
        .layer(middleware::from_fn_with_state(auth_state, auth_middleware))
        .with_state(state)
}

fn credential_matches(value: &str, token: &str) -> bool {
    let trimmed = value.trim();
    if trimmed == token {
        return true;
    }
    trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        == Some(token)
}

pub(crate) fn request_authorized(headers: &HeaderMap, query: Option<&str>, token: &str) -> bool {
    if let Some(value) = headers.get("x-proxy-token").and_then(|value| value.to_str().ok()) {
        if value.trim() == token {
            return true;
        }
    }
    for name in [
        "authorization",
        "x-api-key",
        "api-key",
        "x-goog-api-key",
        "anthropic-api-key",
        "x-stainless-api-key",
    ] {
        if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
            if credential_matches(value, token) {
                return true;
            }
        }
    }
    if let Some(query) = query {
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=') {
                if matches!(key, "key" | "token" | "api_key") && value == token {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) async fn auth_middleware(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let config = state.config();
    let Some(token) = config.client_token.as_deref() else {
        return next.run(request).await;
    };
    let path = request.uri().path();
    if matches!(path, "/" | "/healthz" | "/__proxy/healthz") {
        return next.run(request).await;
    }
    if request_authorized(request.headers(), request.uri().query(), token) {
        next.run(request).await
    } else {
        error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized: provide the configured client token",
        )
    }
}

pub(crate) fn json_response(status: StatusCode, value: Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub(crate) fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({ "error": { "message": message } }))
}

fn copy_response_headers(
    mut builder: axum::http::response::Builder,
    headers: &HeaderMap,
) -> axum::http::response::Builder {
    for (name, value) in headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
                | "set-cookie"
        ) {
            continue;
        }
        builder = builder.header(name.clone(), value.clone());
    }
    builder
}

pub(crate) fn buffered_response(status: StatusCode, headers: &HeaderMap, body: Bytes) -> Response {
    let builder = copy_response_headers(Response::builder().status(status), headers);
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub(crate) fn streaming_response(
    status: StatusCode,
    headers: &HeaderMap,
    stream: impl futures_util::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
) -> Response {
    let mapped = stream.map(|result| result.map_err(std::io::Error::other));
    let builder = copy_response_headers(Response::builder().status(status), headers);
    builder
        .body(Body::from_stream(mapped))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn forward_headers(builder: reqwest::RequestBuilder, headers: &HeaderMap, session: &str) -> reqwest::RequestBuilder {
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
    let next = next.header(crate::session::UPSTREAM_SESSION_HEADER, session);
    crate::cli_headers::apply(next)
}

pub(crate) fn retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_retry_after(value, now_ms()))
}

async fn proxy(state: AppState, request: Request, subpath: &str) -> Response {
    let headers = request.headers().clone();
    if headers
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase().contains("websocket"))
        .unwrap_or(false)
    {
        return error_response(
            StatusCode::UPGRADE_REQUIRED,
            "WebSocket delta mode is not supported; use full-context HTTP/SSE streaming",
        );
    }
    let query = request.uri().query().map(str::to_string);
    let mut body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let decoded = match decode_request_body(&headers, &body) {
        Ok(decoded) => Bytes::from(decoded),
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
    };
    let session = extract_session(&headers, &decoded);
    let upstream_session = crate::session::upstream_session_id(session.as_deref());
    body = decoded;
    let mut parsed_body = serde_json::from_slice::<Value>(&body).ok();
    let model = parsed_body
        .as_ref()
        .and_then(|value| value.get("model").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let mapped_model = state.config().map_model(&model).to_string();
    if mapped_model != model {
        if let Some(Value::Object(map)) = parsed_body.as_mut() {
            map.insert("model".to_string(), Value::String(mapped_model.clone()));
            if let Ok(serialized) = serde_json::to_vec(&Value::Object(map.clone())) {
                body = Bytes::from(serialized);
            }
        }
    }
    let wants_stream = parsed_body
        .as_ref()
        .and_then(|value| value.get("stream").and_then(Value::as_bool))
        .unwrap_or(false);

    let account_ids = state.config().account_ids_for_model(&mapped_model);
    let ordered = state
        .pool
        .order_ids_with_session(&account_ids, &mapped_model, session.as_deref());
    if ordered.is_empty() {
        return error_response(
            StatusCode::BAD_GATEWAY,
            "no Command Code account available for this model",
        );
    }

    let mut last_response: Option<Response> = None;
    for account_id in ordered {
        let Some(account) = state.account(&account_id) else {
            continue;
        };
        let mut url = format!("{}/provider/v1/{subpath}", state.config().base_url);
        if let Some(query) = query.as_deref() {
            url.push('?');
            url.push_str(query);
        }
        let builder = state.client.request(Method::POST, &url);
        let builder = forward_headers(builder, &headers, &upstream_session)
            .bearer_auth(account.resolve_key())
            .body(body.clone());
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let upstream_headers = response.headers().clone();
                if status.is_success() {
                    state.pool.record_success_with_session(&account_id, session.as_deref());
                    let content_type = upstream_headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let is_stream = wants_stream
                        || content_type.contains("text/event-stream")
                        || content_type.contains("ndjson")
                        || content_type.contains("jsonl");
                    if is_stream {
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
                                let classification = state.pool.record_failure(&account_id, &mapped_model, &info);
                                let status_code = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
                                let message = crate::classify::redact_message(&error.message);
                                if classification.is_some() {
                                    eprintln!("[proxy] account {account_id} stream error ({}), rotating", error.status);
                                    last_response = Some(error_response(status_code, &message));
                                    continue;
                                }
                                return error_response(status_code, &message);
                            }
                        };
                        if state.config().features.usage {
                            let tapped = UsageTapStream::new(stream, Some(state.pool.clone()), account_id.clone())
                                .with_context(mapped_model.clone(), "proxy");
                            return streaming_response(status, &upstream_headers, tapped);
                        }
                        return streaming_response(status, &upstream_headers, stream);
                    }
                    let buffered = response.bytes().await.unwrap_or_default();
                    if state.config().features.usage {
                        record_usage_body_event(&state.pool, &account_id, &buffered, &mapped_model, "proxy");
                    }
                    return buffered_response(status, &upstream_headers, buffered);
                }
                let retry_after = retry_after_ms(&upstream_headers);
                let upstream_body = response.bytes().await.unwrap_or_default();
                let info = FailureInfo {
                    status: status.as_u16(),
                    retry_after_ms: retry_after,
                    body: String::from_utf8_lossy(&upstream_body).to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &mapped_model, &info);
                if classification.is_some() {
                    eprintln!("[proxy] account {account_id} failed ({}), rotating", info.status);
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
                let classification = state.pool.record_failure(&account_id, &mapped_model, &info);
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
    last_response
        .unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "no healthy Command Code account available"))
}

async fn chat_completions(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "chat/completions").await
}

async fn embeddings(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "embeddings").await
}

async fn messages(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "messages").await
}

async fn message_count_tokens(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "messages/count_tokens").await
}

async fn responses(State(state): State<AppState>, request: Request) -> Response {
    proxy(state, request, "responses").await
}

async fn models(State(state): State<AppState>, request: Request) -> Response {
    let query = request.uri().query().map(str::to_string);
    match fetch_models(&state, query.as_deref()).await {
        Ok(result) => buffered_response(result.0, &result.1, result.2),
        Err(response) => response,
    }
}

async fn model(State(state): State<AppState>, request: Request) -> Response {
    let rest = request
        .uri()
        .path()
        .strip_prefix("/v1/models/")
        .unwrap_or("")
        .to_string();
    proxy_get(state, &format!("models/{rest}")).await
}

async fn proxy_get(state: AppState, subpath: &str) -> Response {
    let account_ids = state.config().account_ids();
    let ordered = state.pool.order_ids(&account_ids, "");
    if ordered.is_empty() {
        return error_response(StatusCode::BAD_GATEWAY, "no Command Code account configured");
    }
    let url = format!("{}/provider/v1/{subpath}", state.config().base_url);
    let mut last_response: Option<Response> = None;
    for account_id in ordered {
        let Some(account) = state.account(&account_id) else {
            continue;
        };
        let builder = crate::cli_headers::apply(
            state
                .client
                .request(Method::GET, &url)
                .bearer_auth(account.resolve_key()),
        );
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
                return last_response.unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "upstream error"));
            }
        }
    }
    last_response
        .unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "no healthy Command Code account available"))
}

/// Fetch the upstream model catalog with sticky failover. Used by OpenAI,
/// Gemini and Ollama model listings.
pub(crate) async fn fetch_models(
    state: &AppState,
    query: Option<&str>,
) -> Result<(StatusCode, HeaderMap, Bytes), Response> {
    let account_ids = state.config().account_ids();
    let ordered = state.pool.order_ids(&account_ids, "");
    if ordered.is_empty() {
        return Err(error_response(
            StatusCode::BAD_GATEWAY,
            "no Command Code account configured",
        ));
    }
    let mut url = format!("{}/provider/v1/models", state.config().base_url);
    if let Some(query) = query {
        url.push('?');
        url.push_str(query);
    }
    let mut last_response: Option<Response> = None;
    for account_id in ordered {
        let Some(account) = state.account(&account_id) else {
            continue;
        };
        let builder = crate::cli_headers::apply(
            state
                .client
                .request(Method::GET, &url)
                .bearer_auth(account.resolve_key()),
        );
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let headers = response.headers().clone();
                let body = response.bytes().await.unwrap_or_default();
                if status.is_success() {
                    state.pool.record_success(&account_id);
                    return Ok((status, headers, body));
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
                return Err(buffered_response(status, &headers, body));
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
                return Err(last_response.unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "upstream error")));
            }
        }
    }
    Err(last_response
        .unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "no healthy Command Code account available")))
}

fn account_pairs(state: &AppState) -> Vec<(String, String)> {
    state
        .config()
        .accounts
        .iter()
        .map(|account| (account.id.clone(), account.label.clone()))
        .collect()
}

fn admin_response(state: &AppState) -> Response {
    let accounts = account_pairs(state);
    Json(json!({
        "ok": true,
        "current": state.pool.statuses(&accounts).into_iter().find(|entry| entry.current).map(|entry| entry.id),
        "accounts": state.pool.statuses(&accounts)
    }))
    .into_response()
}

async fn api_accounts(State(state): State<AppState>) -> Response {
    let accounts = account_pairs(&state);
    Json(json!({
        "accounts": state.pool.statuses(&accounts),
        "usage": state.pool.usage_report(&accounts)
    }))
    .into_response()
}

async fn admin_use(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.config().account(&id).is_none() {
        return error_response(StatusCode::NOT_FOUND, &format!("unknown account: {id}"));
    }
    state.pool.set_current(&id);
    admin_response(&state)
}

async fn admin_enable(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.config().account(&id).is_none() {
        return error_response(StatusCode::NOT_FOUND, &format!("unknown account: {id}"));
    }
    state.pool.enable_account(&id);
    admin_response(&state)
}

async fn admin_disable(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.config().account(&id).is_none() {
        return error_response(StatusCode::NOT_FOUND, &format!("unknown account: {id}"));
    }
    state.pool.disable_account(&id, "manual");
    admin_response(&state)
}

async fn admin_reset_one(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.config().account(&id).is_none() {
        return error_response(StatusCode::NOT_FOUND, &format!("unknown account: {id}"));
    }
    state.pool.reset_accounts(Some(&id));
    admin_response(&state)
}

async fn admin_reset_all(State(state): State<AppState>) -> Response {
    state.pool.reset_accounts(None);
    admin_response(&state)
}

async fn admin_reload(State(state): State<AppState>) -> Response {
    match state.reload() {
        Ok(()) => json_response(StatusCode::OK, json!({"ok": true})),
        Err(error) => error_response(StatusCode::BAD_REQUEST, &error),
    }
}

fn metric_label(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

async fn metrics(State(state): State<AppState>) -> Response {
    let accounts = account_pairs(&state);
    let statuses = state.pool.statuses(&accounts);
    let report = state.pool.usage_report(&accounts);
    let mut out = String::new();
    out.push_str("# HELP commandcode_fleet_up Whether the proxy is up.\n");
    out.push_str("# TYPE commandcode_fleet_up gauge\n");
    out.push_str("commandcode_fleet_up 1\n");
    out.push_str("# HELP commandcode_fleet_account_healthy Healthy account flag.\n");
    out.push_str("# TYPE commandcode_fleet_account_healthy gauge\n");
    for status in &statuses {
        let labels = format!("account=\"{}\"", metric_label(&status.id));
        out.push_str(&format!(
            "commandcode_fleet_account_healthy{{{labels}}} {}\n",
            if status.healthy { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "commandcode_fleet_account_disabled{{{labels}}} {}\n",
            if status.disabled { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "commandcode_fleet_account_current{{{labels}}} {}\n",
            if status.current { 1 } else { 0 }
        ));
    }
    out.push_str("# HELP commandcode_fleet_requests_total Requests attributed to an account.\n");
    out.push_str("# TYPE commandcode_fleet_requests_total counter\n");
    out.push_str("# HELP commandcode_fleet_tokens_total Tokens attributed to an account and kind.\n");
    out.push_str("# TYPE commandcode_fleet_tokens_total counter\n");
    for entry in &report.accounts {
        let labels = format!("account=\"{}\"", metric_label(&entry.id));
        out.push_str(&format!(
            "commandcode_fleet_requests_total{{{labels}}} {}\n",
            entry.usage.requests
        ));
        for (kind, value) in [
            ("input", entry.usage.input_tokens),
            ("output", entry.usage.output_tokens),
            ("cache_read", entry.usage.cache_read_tokens),
            ("reasoning", entry.usage.reasoning_tokens),
        ] {
            out.push_str(&format!(
                "commandcode_fleet_tokens_total{{{labels},kind=\"{kind}\"}} {value}\n"
            ));
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")
        .body(Body::from(out))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn dashboard() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Body::from(DASHBOARD_HTML))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn usage(State(state): State<AppState>) -> Response {
    let accounts = account_pairs(&state);
    Json(state.pool.usage_report(&accounts)).into_response()
}

async fn health(State(state): State<AppState>) -> Response {
    let accounts = account_pairs(&state);
    let statuses = state.pool.statuses(&accounts);
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "provider": "commandcode",
        "base_url": state.config().base_url,
        "features": state.config().features,
        "accounts": statuses,
    }))
    .into_response()
}
