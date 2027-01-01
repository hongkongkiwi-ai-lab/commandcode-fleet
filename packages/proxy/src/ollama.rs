use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use chrono::Utc;
use futures_util::{Stream, StreamExt};
use serde_json::{json, Map, Value};

use crate::classify::FailureInfo;
use crate::http_body::decode_request_body;
use crate::server::{fetch_models, json_response, retry_after_ms, AppState};
use crate::session::extract_session;
use crate::usage::{record_usage_body_event, UsageTapStream};

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Chat,
    Generate,
}

fn as_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite() && *number >= 0.0)
            .map(|number| number as u64)
    })
}

fn ollama_error(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({"error": message}))
}

fn message_from_body(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .or_else(|| value.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(500).collect())
}

fn ollama_error_from_upstream(status: StatusCode, body: &[u8]) -> Response {
    ollama_error(status, &message_from_body(body))
}

fn apply_options(root: &mut Map<String, Value>, body: &Value) {
    let Some(options) = body.get("options").and_then(Value::as_object) else {
        return;
    };
    for (source, target) in [
        ("temperature", "temperature"),
        ("top_p", "top_p"),
        ("topP", "top_p"),
        ("num_predict", "max_tokens"),
        ("stop", "stop"),
        ("presence_penalty", "presence_penalty"),
        ("frequency_penalty", "frequency_penalty"),
        ("seed", "seed"),
    ] {
        if let Some(value) = options.get(source) {
            root.insert(target.to_string(), value.clone());
        }
    }
}

fn sniff_mime(base64: &str) -> &'static str {
    let head = base64.trim_start();
    if head.starts_with("iVBORw0KGgo") {
        "image/png"
    } else if head.starts_with("/9j/") {
        "image/jpeg"
    } else if head.starts_with("R0lGOD") {
        "image/gif"
    } else if head.starts_with("UklGR") {
        "image/webp"
    } else if head.starts_with("Qk0") {
        "image/bmp"
    } else {
        "image/png"
    }
}

fn image_part(base64: &str) -> Value {
    json!({
        "type": "image_url",
        "image_url": {"url": format!("data:{};base64,{base64}", sniff_mime(base64))}
    })
}

fn chat_request_to_openai(body: &Value, stream: bool) -> Result<Value, String> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "missing model".to_string())?;
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing messages".to_string())?;
    let mut openai_messages = Vec::new();
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("user");
        let images = message
            .get("images")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let raw_content = message.get("content");
        let content = if !images.is_empty() {
            let mut parts = Vec::new();
            match raw_content {
                Some(Value::String(text)) if !text.is_empty() => {
                    parts.push(json!({"type": "text", "text": text}));
                }
                Some(Value::Array(items)) => parts.extend(items.clone()),
                _ => {}
            }
            for image in images {
                if let Some(data) = image.as_str() {
                    parts.push(image_part(data));
                }
            }
            Value::Array(parts)
        } else {
            match raw_content {
                Some(Value::String(text)) => Value::String(text.clone()),
                Some(Value::Array(items)) => Value::Array(items.clone()),
                Some(Value::Null) | None => Value::String(String::new()),
                Some(other) => other.clone(),
            }
        };

        let mut converted = Map::new();
        converted.insert("role".to_string(), json!(role));
        let mut tool_calls = Vec::new();
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for (index, call) in calls.iter().enumerate() {
                let function = call.get("function").unwrap_or(&Value::Null);
                let name = function.get("name").and_then(Value::as_str).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let arguments = match function.get("arguments") {
                    Some(Value::String(text)) => text.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".to_string(),
                };
                tool_calls.push(json!({
                    "id": call
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{index}")),
                    "type": "function",
                    "function": {"name": name, "arguments": arguments}
                }));
            }
        }
        if !tool_calls.is_empty() {
            if content == Value::String(String::new()) {
                converted.insert("content".to_string(), Value::Null);
            } else {
                converted.insert("content".to_string(), content);
            }
            converted.insert("tool_calls".to_string(), Value::Array(tool_calls));
        } else {
            converted.insert("content".to_string(), content);
        }
        if role == "tool" {
            let id = message
                .get("tool_call_id")
                .or_else(|| message.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            converted.insert("tool_call_id".to_string(), json!(id));
        }
        openai_messages.push(Value::Object(converted));
    }

    let mut root = Map::new();
    root.insert("model".to_string(), json!(model));
    root.insert("messages".to_string(), Value::Array(openai_messages));
    root.insert("stream".to_string(), Value::Bool(stream));
    apply_options(&mut root, body);
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        if !tools.is_empty() {
            root.insert("tools".to_string(), Value::Array(tools.clone()));
        }
    }
    Ok(Value::Object(root))
}

fn generate_request_to_openai(body: &Value, stream: bool) -> Result<Value, String> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "missing model".to_string())?;
    let mut messages = Vec::new();
    if let Some(system) = body.get("system").and_then(Value::as_str) {
        if !system.is_empty() {
            messages.push(json!({"role": "system", "content": system}));
        }
    }
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let images = body
        .get("images")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let content = if images.is_empty() {
        Value::String(prompt.to_string())
    } else {
        let mut parts = Vec::new();
        if !prompt.is_empty() {
            parts.push(json!({"type": "text", "text": prompt}));
        }
        for image in images {
            if let Some(data) = image.as_str() {
                parts.push(image_part(data));
            }
        }
        Value::Array(parts)
    };
    messages.push(json!({"role": "user", "content": content}));

    let mut root = Map::new();
    root.insert("model".to_string(), json!(model));
    root.insert("messages".to_string(), Value::Array(messages));
    root.insert("stream".to_string(), Value::Bool(stream));
    apply_options(&mut root, body);
    Ok(Value::Object(root))
}

fn usage_counts(usage: Option<&Value>) -> (u64, u64) {
    let Some(object) = usage.and_then(Value::as_object) else {
        return (0, 0);
    };
    let prompt = object
        .get("prompt_tokens")
        .or_else(|| object.get("input_tokens"))
        .or_else(|| object.get("inputTokens"))
        .and_then(as_u64)
        .unwrap_or(0);
    let completion = object
        .get("completion_tokens")
        .or_else(|| object.get("output_tokens"))
        .or_else(|| object.get("outputTokens"))
        .and_then(as_u64)
        .unwrap_or(0);
    (prompt, completion)
}

fn ollama_tool_calls(message: &Value) -> Vec<Value> {
    let mut calls = Vec::new();
    let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) else {
        return calls;
    };
    for call in tool_calls {
        let function = call.get("function").unwrap_or(&Value::Null);
        let name = function.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let arguments = match function.get("arguments") {
            Some(Value::String(text)) => serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({})),
            Some(other) => other.clone(),
            None => json!({}),
        };
        calls.push(json!({"function": {"name": name, "arguments": arguments}}));
    }
    calls
}

fn map_done_reason(reason: Option<&str>) -> &'static str {
    match reason.unwrap_or("stop") {
        "length" | "max_tokens" | "max_output_tokens" => "length",
        "tool_calls" | "function_call" => "stop",
        _ => "stop",
    }
}

fn openai_to_ollama(mode: Mode, model: &str, value: &Value) -> Value {
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let content = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    };
    let (prompt, eval) = usage_counts(value.get("usage"));
    let reason = map_done_reason(choice.get("finish_reason").and_then(Value::as_str));
    let created_at = Utc::now().to_rfc3339();
    match mode {
        Mode::Chat => {
            let mut converted = Map::new();
            converted.insert("role".to_string(), json!("assistant"));
            converted.insert("content".to_string(), json!(content));
            let reasoning = message
                .get("reasoning_content")
                .or_else(|| message.get("reasoning"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !reasoning.is_empty() {
                converted.insert("thinking".to_string(), json!(reasoning));
            }
            let tool_calls = ollama_tool_calls(&message);
            if !tool_calls.is_empty() {
                converted.insert("tool_calls".to_string(), Value::Array(tool_calls));
            }
            json!({
                "model": model,
                "created_at": created_at,
                "message": Value::Object(converted),
                "done": true,
                "done_reason": reason,
                "prompt_eval_count": prompt,
                "eval_count": eval
            })
        }
        Mode::Generate => json!({
            "model": model,
            "created_at": created_at,
            "response": content,
            "done": true,
            "done_reason": reason,
            "prompt_eval_count": prompt,
            "eval_count": eval
        }),
    }
}

#[derive(Default)]
struct ToolCallAccum {
    name: String,
    arguments: String,
}

struct OllamaStreamState {
    model: String,
    mode: Mode,
    tool_calls: BTreeMap<u64, ToolCallAccum>,
    usage: Option<Value>,
    finish_reason: Option<String>,
    done_emitted: bool,
}

impl OllamaStreamState {
    fn new(model: &str, mode: Mode) -> Self {
        OllamaStreamState {
            model: model.to_string(),
            mode,
            tool_calls: BTreeMap::new(),
            usage: None,
            finish_reason: None,
            done_emitted: false,
        }
    }

    fn text_chunk(&self, content: &str) -> Value {
        let created_at = Utc::now().to_rfc3339();
        match self.mode {
            Mode::Chat => json!({
                "model": self.model,
                "created_at": created_at,
                "message": {"role": "assistant", "content": content},
                "done": false
            }),
            Mode::Generate => json!({
                "model": self.model,
                "created_at": created_at,
                "response": content,
                "done": false
            }),
        }
    }

    fn process_chunk(&mut self, chunk: &Value) -> Vec<Value> {
        let mut output = Vec::new();
        if let Some(usage) = chunk.get("usage") {
            if usage.is_object() {
                self.usage = Some(usage.clone());
            }
        }
        let Some(choices) = chunk.get("choices").and_then(Value::as_array) else {
            return output;
        };
        for choice in choices {
            let delta = choice.get("delta").unwrap_or(&Value::Null);
            if let Some(content) = delta.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    output.push(self.text_chunk(content));
                }
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (position, call) in tool_calls.iter().enumerate() {
                    let key = call
                        .get("index")
                        .or_else(|| call.get("id"))
                        .and_then(as_u64)
                        .unwrap_or(position as u64);
                    let entry = self.tool_calls.entry(key).or_default();
                    if let Some(function) = call.get("function") {
                        if let Some(name) = function.get("name").and_then(Value::as_str) {
                            if !name.is_empty() && entry.name.is_empty() {
                                entry.name = name.to_string();
                            }
                        }
                        if let Some(arguments) = function.get("arguments") {
                            match arguments {
                                Value::String(fragment) => entry.arguments.push_str(fragment),
                                other => entry.arguments.push_str(&other.to_string()),
                            }
                        }
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                if !reason.is_empty() {
                    self.finish_reason = Some(reason.to_string());
                }
            }
        }
        output
    }

    fn finish_chunks(&mut self) -> Vec<Value> {
        if self.done_emitted {
            return Vec::new();
        }
        self.done_emitted = true;
        let (prompt, eval) = usage_counts(self.usage.as_ref());
        let reason = map_done_reason(self.finish_reason.as_deref());
        let created_at = Utc::now().to_rfc3339();
        let mut tool_calls = Vec::new();
        for (_, call) in std::mem::take(&mut self.tool_calls) {
            if call.name.is_empty() {
                continue;
            }
            let arguments = serde_json::from_str::<Value>(&call.arguments).unwrap_or_else(|_| json!({}));
            tool_calls.push(json!({"function": {"name": call.name, "arguments": arguments}}));
        }
        match self.mode {
            Mode::Chat => {
                let mut message = Map::new();
                message.insert("role".to_string(), json!("assistant"));
                message.insert("content".to_string(), json!(""));
                if !tool_calls.is_empty() {
                    message.insert("tool_calls".to_string(), Value::Array(tool_calls));
                }
                vec![json!({
                    "model": self.model,
                    "created_at": created_at,
                    "message": Value::Object(message),
                    "done": true,
                    "done_reason": reason,
                    "prompt_eval_count": prompt,
                    "eval_count": eval
                })]
            }
            Mode::Generate => vec![json!({
                "model": self.model,
                "created_at": created_at,
                "response": "",
                "done": true,
                "done_reason": reason,
                "prompt_eval_count": prompt,
                "eval_count": eval
            })],
        }
    }
}

struct OllamaNdjsonStream {
    inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
    buffer: Vec<u8>,
    state: OllamaStreamState,
    pending: VecDeque<Bytes>,
    failed: Option<std::io::Error>,
    done: bool,
}

impl OllamaNdjsonStream {
    fn new(inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>, model: &str, mode: Mode) -> Self {
        OllamaNdjsonStream {
            inner,
            buffer: Vec::new(),
            state: OllamaStreamState::new(model, mode),
            pending: VecDeque::new(),
            failed: None,
            done: false,
        }
    }

    fn emit(&mut self, value: Value) {
        if let Ok(json) = serde_json::to_string(&value) {
            self.pending.push_back(Bytes::from(format!("{json}\n")));
        }
    }

    fn emit_all(&mut self, values: Vec<Value>) {
        for value in values {
            self.emit(value);
        }
    }

    fn finalize(&mut self) {
        let chunks = self.state.finish_chunks();
        self.emit_all(chunks);
    }

    fn process_line(&mut self, raw: &[u8]) {
        let trimmed = std::str::from_utf8(raw).map(str::trim).unwrap_or("");
        if trimmed.is_empty() {
            return;
        }
        let payload = match trimmed.strip_prefix("data:") {
            Some(rest) => rest.trim(),
            None => trimmed,
        };
        if payload.is_empty() {
            return;
        }
        if payload == "[DONE]" {
            self.finalize();
            return;
        }
        if let Ok(value) = serde_json::from_str::<Value>(payload) {
            let chunks = self.state.process_chunk(&value);
            self.emit_all(chunks);
        }
    }

    fn feed(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=position).collect();
            self.process_line(&line[..position]);
        }
    }

    fn finish_tail(&mut self) {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.process_line(&tail);
        }
        self.finalize();
    }
}

impl Stream for OllamaNdjsonStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        loop {
            if let Some(chunk) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(chunk)));
            }
            if let Some(error) = this.failed.take() {
                return Poll::Ready(Some(Err(error)));
            }
            if this.done {
                return Poll::Ready(None);
            }
            match this.inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => this.feed(&chunk),
                Poll::Ready(Some(Err(error))) => {
                    this.finish_tail();
                    this.failed = Some(std::io::Error::other(error));
                    this.done = true;
                }
                Poll::Ready(None) => {
                    this.finish_tail();
                    this.done = true;
                }
            }
        }
    }
}

fn ndjson_response(stream: OllamaNdjsonStream) -> Response {
    let mapped = stream.map(|result| result.map_err(std::io::Error::other));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(Body::from_stream(mapped))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub async fn chat(State(state): State<AppState>, request: Request) -> Response {
    handle(state, request, Mode::Chat).await
}

pub async fn generate(State(state): State<AppState>, request: Request) -> Response {
    handle(state, request, Mode::Generate).await
}

async fn handle(state: AppState, request: Request, mode: Mode) -> Response {
    let headers = request.headers().clone();
    let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return ollama_error(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let body = match decode_request_body(&headers, &body) {
        Ok(decoded) => decoded,
        Err(error) => return ollama_error(StatusCode::BAD_REQUEST, &error),
    };
    let session = extract_session(&headers, &body);
    let upstream_session = crate::session::upstream_session_id(session.as_deref());
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return ollama_error(StatusCode::BAD_REQUEST, &format!("invalid JSON body: {error}")),
    };
    let Some(model) = value
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
    else {
        return ollama_error(StatusCode::BAD_REQUEST, "missing model");
    };
    let upstream_model = state.config().map_model(&model).to_string();
    let mut value = value;
    if upstream_model != model {
        if let Some(map) = value.as_object_mut() {
            map.insert("model".to_string(), json!(upstream_model));
        }
    }
    let stream = value.get("stream").and_then(Value::as_bool).unwrap_or(true);
    let mode_label = match mode {
        Mode::Chat => "ollama-chat",
        Mode::Generate => "ollama-generate",
    };
    let upstream_body = match mode {
        Mode::Chat => chat_request_to_openai(&value, stream),
        Mode::Generate => generate_request_to_openai(&value, stream),
    };
    let upstream_body = match upstream_body {
        Ok(body) => body,
        Err(message) => return ollama_error(StatusCode::BAD_REQUEST, &message),
    };
    let upstream_bytes = serde_json::to_vec(&upstream_body).unwrap_or_default();

    let account_ids = state.config().account_ids_for_model(&upstream_model);
    let ordered = state
        .pool
        .order_ids_with_session(&account_ids, &upstream_model, session.as_deref());
    if ordered.is_empty() {
        return ollama_error(
            StatusCode::BAD_GATEWAY,
            "no Command Code account available for this model",
        );
    }
    let url = format!("{}/provider/v1/chat/completions", state.config().base_url);
    let mut last_error: Option<Response> = None;

    for account_id in ordered {
        let Some(account) = state.account(&account_id) else {
            continue;
        };
        let builder = crate::cli_headers::apply(
            state
                .client
                .post(&url)
                .header(header::CONTENT_TYPE, "application/json")
                .bearer_auth(account.resolve_key())
                .body(upstream_bytes.clone()),
        )
        .header(crate::session::UPSTREAM_SESSION_HEADER, &upstream_session);
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let headers = response.headers().clone();
                if status.is_success() {
                    state.pool.record_success_with_session(&account_id, session.as_deref());
                    if stream {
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
                                let classification = state.pool.record_failure(&account_id, &upstream_model, &info);
                                let status_code = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
                                let message = crate::classify::redact_message(&error.message);
                                if classification.is_some() {
                                    last_error = Some(ollama_error(status_code, &message));
                                    continue;
                                }
                                return ollama_error(status_code, &message);
                            }
                        };
                        let inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>> =
                            if state.config().features.usage {
                                Box::pin(
                                    UsageTapStream::new(stream, Some(state.pool.clone()), account_id.clone())
                                        .with_context(upstream_model.clone(), mode_label),
                                )
                            } else {
                                stream
                            };
                        return ndjson_response(OllamaNdjsonStream::new(inner, &model, mode));
                    }
                    let buffered = response.bytes().await.unwrap_or_default();
                    if state.config().features.usage {
                        record_usage_body_event(&state.pool, &account_id, &buffered, &upstream_model, mode_label);
                    }
                    let upstream_json: Value = match serde_json::from_slice(&buffered) {
                        Ok(value) => value,
                        Err(_) => return ollama_error(StatusCode::BAD_GATEWAY, "upstream returned invalid JSON"),
                    };
                    return json_response(StatusCode::OK, openai_to_ollama(mode, &model, &upstream_json));
                }
                let upstream_error = response.bytes().await.unwrap_or_default();
                let info = FailureInfo {
                    status: status.as_u16(),
                    retry_after_ms: retry_after_ms(&headers),
                    body: String::from_utf8_lossy(&upstream_error).to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &upstream_model, &info);
                if classification.is_some() {
                    last_error = Some(ollama_error_from_upstream(status, &upstream_error));
                    continue;
                }
                return ollama_error_from_upstream(status, &upstream_error);
            }
            Err(error) => {
                let info = FailureInfo {
                    status: 502,
                    retry_after_ms: None,
                    body: error.to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &upstream_model, &info);
                last_error = Some(ollama_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream transport error: {error}"),
                ));
                if classification.is_some() {
                    continue;
                }
                return last_error
                    .take()
                    .unwrap_or_else(|| ollama_error(StatusCode::BAD_GATEWAY, "upstream error"));
            }
        }
    }
    last_error.unwrap_or_else(|| ollama_error(StatusCode::BAD_GATEWAY, "no healthy Command Code account available"))
}

pub async fn tags(State(state): State<AppState>) -> Response {
    match fetch_models(&state, Some("view=client")).await {
        Ok((_status, _headers, body)) => {
            let value: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let items = value
                .get("data")
                .or_else(|| value.get("models"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut models = Vec::new();
            for item in items {
                if item.get("hidden").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let Some(id) = item
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("name").and_then(Value::as_str))
                else {
                    continue;
                };
                let details = model_details(&item, id);
                models.push(json!({
                    "name": id,
                    "model": id,
                    "modified_at": Utc::now().to_rfc3339(),
                    "size": 0,
                    "digest": "",
                    "details": details
                }));
            }
            json_response(StatusCode::OK, json!({"models": models}))
        }
        Err(response) => {
            let status = response.status();
            let body = to_bytes(response.into_body(), MAX_REQUEST_BYTES)
                .await
                .unwrap_or_default();
            ollama_error_from_upstream(status, &body)
        }
    }
}

fn model_details(item: &Value, fallback: &str) -> Value {
    let display = item
        .pointer("/display/label")
        .and_then(Value::as_str)
        .or_else(|| item.get("name").and_then(Value::as_str))
        .unwrap_or(fallback);
    let context = item
        .get("context_length")
        .or_else(|| item.get("contextWindow"))
        .and_then(as_u64);
    let has_image = item
        .get("inputModalities")
        .and_then(Value::as_array)
        .map(|modalities| modalities.iter().any(|modality| modality.as_str() == Some("image")))
        .unwrap_or(false);
    json!({
        "family": "",
        "families": [],
        "parameter_size": "",
        "quantization_level": "",
        "format": "",
        "display_name": display,
        "context_length": context,
        "vision": has_image
    })
}

pub async fn show(State(state): State<AppState>, request: Request) -> Response {
    let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return ollama_error(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let value: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(model) = value
        .get("model")
        .or_else(|| value.get("name"))
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
    else {
        return ollama_error(StatusCode::BAD_REQUEST, "missing model");
    };
    let target = model.strip_prefix("models/").unwrap_or(model);
    let (item, details) = match fetch_models(&state, Some("view=client")).await {
        Ok((_status, _headers, body)) => {
            let catalog: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let found = catalog
                .get("data")
                .or_else(|| catalog.get("models"))
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find(|item| {
                        item.get("id").and_then(Value::as_str) == Some(target)
                            || item.get("name").and_then(Value::as_str) == Some(target)
                    })
                })
                .cloned()
                .unwrap_or_else(|| json!({}));
            let details = model_details(&found, target);
            (found, details)
        }
        Err(response) => {
            let status = response.status();
            let body = to_bytes(response.into_body(), MAX_REQUEST_BYTES)
                .await
                .unwrap_or_default();
            if status.is_client_error() || status.is_server_error() {
                return ollama_error_from_upstream(status, &body);
            }
            (json!({}), model_details(&json!({}), target))
        }
    };
    let capabilities = if details.get("vision").and_then(Value::as_bool) == Some(true) {
        json!(["completion", "tools", "vision"])
    } else {
        json!(["completion", "tools"])
    };
    json_response(
        StatusCode::OK,
        json!({
            "modelfile": format!("FROM {model}"),
            "parameters": "",
            "template": "",
            "details": details,
            "model_info": item,
            "capabilities": capabilities,
            "modified_at": Utc::now().to_rfc3339()
        }),
    )
}

async fn handle_embeddings(state: AppState, request: Request, legacy: bool) -> Response {
    let headers = request.headers().clone();
    let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return ollama_error(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let body = match decode_request_body(&headers, &body) {
        Ok(decoded) => decoded,
        Err(error) => return ollama_error(StatusCode::BAD_REQUEST, &error),
    };
    let session = extract_session(&headers, &body);
    let upstream_session = crate::session::upstream_session_id(session.as_deref());
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return ollama_error(StatusCode::BAD_REQUEST, &format!("invalid JSON body: {error}")),
    };
    let Some(model) = value
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
    else {
        return ollama_error(StatusCode::BAD_REQUEST, "missing model");
    };
    let input = if legacy {
        value.get("prompt").cloned()
    } else {
        value.get("input").or_else(|| value.get("prompt")).cloned()
    };
    let Some(input) = input else {
        return ollama_error(StatusCode::BAD_REQUEST, "missing prompt or input");
    };
    let upstream_model = state.config().map_model(model).to_string();
    let upstream_bytes = serde_json::to_vec(&json!({"model": upstream_model, "input": input})).unwrap_or_default();
    let account_ids = state.config().account_ids_for_model(&upstream_model);
    let ordered = state
        .pool
        .order_ids_with_session(&account_ids, &upstream_model, session.as_deref());
    if ordered.is_empty() {
        return ollama_error(
            StatusCode::BAD_GATEWAY,
            "no Command Code account available for this model",
        );
    }
    let url = format!("{}/provider/v1/embeddings", state.config().base_url);
    let mut last_error: Option<Response> = None;
    for account_id in ordered {
        let Some(account) = state.account(&account_id) else {
            continue;
        };
        let builder = crate::cli_headers::apply(
            state
                .client
                .post(&url)
                .header(header::CONTENT_TYPE, "application/json")
                .bearer_auth(account.resolve_key())
                .body(upstream_bytes.clone()),
        )
        .header(crate::session::UPSTREAM_SESSION_HEADER, &upstream_session);
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                let headers = response.headers().clone();
                if status.is_success() {
                    state.pool.record_success_with_session(&account_id, session.as_deref());
                    let buffered = response.bytes().await.unwrap_or_default();
                    if state.config().features.usage {
                        record_usage_body_event(
                            &state.pool,
                            &account_id,
                            &buffered,
                            &upstream_model,
                            "ollama-embeddings",
                        );
                    }
                    let upstream_json: Value = match serde_json::from_slice(&buffered) {
                        Ok(value) => value,
                        Err(_) => return ollama_error(StatusCode::BAD_GATEWAY, "upstream returned invalid JSON"),
                    };
                    let embeddings: Vec<Value> = upstream_json
                        .get("data")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(|item| item.get("embedding").cloned()).collect())
                        .unwrap_or_default();
                    let (prompt, _) = usage_counts(upstream_json.get("usage"));
                    if legacy {
                        let embedding = embeddings.first().cloned().unwrap_or_else(|| json!([]));
                        return json_response(StatusCode::OK, json!({"embedding": embedding}));
                    }
                    return json_response(
                        StatusCode::OK,
                        json!({
                            "model": model,
                            "embeddings": embeddings,
                            "prompt_eval_count": prompt
                        }),
                    );
                }
                let upstream_error = response.bytes().await.unwrap_or_default();
                let info = FailureInfo {
                    status: status.as_u16(),
                    retry_after_ms: retry_after_ms(&headers),
                    body: String::from_utf8_lossy(&upstream_error).to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &upstream_model, &info);
                if classification.is_some() {
                    last_error = Some(ollama_error_from_upstream(status, &upstream_error));
                    continue;
                }
                return ollama_error_from_upstream(status, &upstream_error);
            }
            Err(error) => {
                let info = FailureInfo {
                    status: 502,
                    retry_after_ms: None,
                    body: error.to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &upstream_model, &info);
                last_error = Some(ollama_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream transport error: {error}"),
                ));
                if classification.is_some() {
                    continue;
                }
                return last_error
                    .take()
                    .unwrap_or_else(|| ollama_error(StatusCode::BAD_GATEWAY, "upstream error"));
            }
        }
    }
    last_error.unwrap_or_else(|| ollama_error(StatusCode::BAD_GATEWAY, "no healthy Command Code account available"))
}

pub async fn embed(State(state): State<AppState>, request: Request) -> Response {
    handle_embeddings(state, request, false).await
}

pub async fn legacy_embeddings(State(state): State<AppState>, request: Request) -> Response {
    handle_embeddings(state, request, true).await
}

pub async fn version() -> Response {
    json_response(StatusCode::OK, json!({"version": env!("CARGO_PKG_VERSION")}))
}
