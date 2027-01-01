use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::{json, Map, Value};

use crate::classify::FailureInfo;
use crate::http_body::decode_request_body;
use crate::server::{fetch_models, json_response, retry_after_ms, AppState};
use crate::session::extract_session;
use crate::usage::{record_usage_body_event, UsageTapStream};

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;

fn as_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite() && *number >= 0.0)
            .map(|number| number as u64)
    })
}

fn as_str_at<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            return Some(text);
        }
    }
    None
}

fn gemini_status_name(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        500 => "INTERNAL",
        502..=504 => "UNAVAILABLE",
        _ => "UNKNOWN",
    }
}

pub fn gemini_error(status: StatusCode, message: &str) -> Response {
    json_response(
        status,
        json!({
            "error": {
                "code": status.as_u16(),
                "message": message,
                "status": gemini_status_name(status),
            }
        }),
    )
}

fn gemini_error_from_upstream(status: StatusCode, body: &[u8]) -> Response {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(500).collect());
    gemini_error(status, &message)
}

fn extract_system(body: &Value) -> String {
    let raw = body.get("systemInstruction").or_else(|| body.get("system_instruction"));
    let Some(raw) = raw else {
        return String::new();
    };
    if let Some(text) = raw.as_str() {
        return text.to_string();
    }
    let parts = raw.get("parts").and_then(Value::as_array).cloned().unwrap_or_default();
    parts
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn map_effort(budget: &Value) -> Option<&'static str> {
    let number = budget
        .as_i64()
        .or_else(|| budget.as_u64().map(|value| value as i64))
        .or_else(|| {
            budget
                .as_f64()
                .filter(|value| value.is_finite())
                .map(|value| value as i64)
        })?;
    if number <= 0 {
        return None;
    }
    Some(if number <= 1024 {
        "low"
    } else if number <= 8192 {
        "medium"
    } else {
        "high"
    })
}

/// Translate a Gemini `generateContent` request into an OpenAI chat-completions body.
pub fn gemini_to_openai(model: &str, body: &Value, stream: bool) -> Result<Value, String> {
    let contents = body
        .get("contents")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing contents".to_string())?;
    let system = extract_system(body);
    let mut messages: Vec<Value> = Vec::new();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }

    for content in contents {
        let role = content.get("role").and_then(Value::as_str).unwrap_or("user");
        let empty: Vec<Value> = Vec::new();
        let parts = content.get("parts").and_then(Value::as_array).unwrap_or(&empty);
        let mut texts: Vec<String> = Vec::new();
        let mut content_parts: Vec<Value> = Vec::new();
        let mut tool_calls: Vec<Value> = Vec::new();
        let mut tool_results: Vec<Value> = Vec::new();
        let mut has_image = false;

        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                texts.push(text.to_string());
                content_parts.push(json!({"type": "text", "text": text}));
            } else if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) {
                let mime = as_str_at(inline, &["mimeType", "mime_type"]).unwrap_or("image/png");
                let data = inline.get("data").and_then(Value::as_str).unwrap_or("");
                if !data.is_empty() {
                    has_image = true;
                    content_parts.push(json!({
                        "type": "image_url",
                        "image_url": {"url": format!("data:{mime};base64,{data}")}
                    }));
                }
            } else if let Some(call) = part.get("functionCall").or_else(|| part.get("function_call")) {
                let name = call.get("name").and_then(Value::as_str).unwrap_or("");
                if !name.is_empty() {
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(json!({
                        "id": name,
                        "type": "function",
                        "function": {"name": name, "arguments": args.to_string()}
                    }));
                }
            } else if let Some(result) = part.get("functionResponse").or_else(|| part.get("function_response")) {
                let name = result.get("name").and_then(Value::as_str).unwrap_or("");
                let response = result.get("response").cloned().unwrap_or_else(|| json!({}));
                let text = match response {
                    Value::String(text) => text,
                    other => other.to_string(),
                };
                tool_results.push(json!({
                    "role": "tool",
                    "tool_call_id": name,
                    "content": text
                }));
            }
        }

        if role == "model" || role == "assistant" {
            let text = texts.join("");
            let mut message = Map::new();
            message.insert("role".to_string(), json!("assistant"));
            message.insert(
                "content".to_string(),
                if text.is_empty() && !tool_calls.is_empty() {
                    Value::Null
                } else {
                    Value::String(text)
                },
            );
            if !tool_calls.is_empty() {
                message.insert("tool_calls".to_string(), Value::Array(tool_calls));
            }
            messages.push(Value::Object(message));
            continue;
        }

        if role == "system" {
            if !texts.is_empty() {
                messages.push(json!({"role": "system", "content": texts.join("\n")}));
            }
            continue;
        }

        messages.extend(tool_results);
        if !content_parts.is_empty() {
            let content = if has_image {
                Value::Array(content_parts)
            } else {
                Value::String(texts.join(""))
            };
            messages.push(json!({"role": "user", "content": content}));
        }
    }

    let mut root = Map::new();
    root.insert("model".to_string(), json!(model));
    root.insert("messages".to_string(), Value::Array(messages));
    root.insert("stream".to_string(), Value::Bool(stream));

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        let mut openai_tools = Vec::new();
        for tool in tools {
            let Some(declarations) = tool
                .get("functionDeclarations")
                .or_else(|| tool.get("function_declarations"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for declaration in declarations {
                let name = declaration.get("name").and_then(Value::as_str).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let description = declaration.get("description").and_then(Value::as_str).unwrap_or("");
                let parameters = declaration
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                openai_tools.push(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": parameters
                    }
                }));
            }
        }
        if !openai_tools.is_empty() {
            root.insert("tools".to_string(), Value::Array(openai_tools));
        }
    }

    if let Some(config) = body.get("toolConfig").or_else(|| body.get("tool_config")) {
        let calling = config
            .get("functionCallingConfig")
            .or_else(|| config.get("function_calling_config"));
        if let Some(mode) = calling.and_then(|value| value.get("mode")).and_then(Value::as_str) {
            let choice = match mode {
                "ANY" => "required",
                "NONE" => "none",
                _ => "auto",
            };
            root.insert("tool_choice".to_string(), json!(choice));
        }
    }

    if let Some(generation) = body
        .get("generationConfig")
        .or_else(|| body.get("generation_config"))
        .and_then(Value::as_object)
    {
        for (gemini_key, openai_key) in [
            ("temperature", "temperature"),
            ("topP", "top_p"),
            ("top_p", "top_p"),
            ("presencePenalty", "presence_penalty"),
            ("frequencyPenalty", "frequency_penalty"),
            ("seed", "seed"),
        ] {
            if let Some(value) = generation.get(gemini_key) {
                root.insert(openai_key.to_string(), value.clone());
            }
        }
        if let Some(value) = generation
            .get("maxOutputTokens")
            .or_else(|| generation.get("max_output_tokens"))
        {
            root.insert("max_tokens".to_string(), value.clone());
        }
        if let Some(value) = generation
            .get("stopSequences")
            .or_else(|| generation.get("stop_sequences"))
        {
            root.insert("stop".to_string(), value.clone());
        }
        if let Some(thinking) = generation
            .get("thinkingConfig")
            .or_else(|| generation.get("thinking_config"))
        {
            if let Some(level) = as_str_at(thinking, &["thinkingLevel", "thinking_level"]) {
                match level.to_ascii_lowercase().as_str() {
                    "low" | "medium" | "high" | "xhigh" | "max" => {
                        root.insert("reasoning_effort".to_string(), json!(level.to_ascii_lowercase()));
                    }
                    _ => {}
                }
            } else if let Some(budget) = thinking
                .get("thinkingBudget")
                .or_else(|| thinking.get("thinking_budget"))
            {
                if let Some(effort) = map_effort(budget) {
                    root.insert("reasoning_effort".to_string(), json!(effort));
                }
            }
        }
    }

    Ok(Value::Object(root))
}

fn map_finish_reason(reason: Option<&str>) -> &'static str {
    match reason.unwrap_or("stop") {
        "stop" | "end_turn" | "tool_calls" | "tool-calls" | "function_call" => "STOP",
        "length" | "max_tokens" | "max_output_tokens" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        "recitation" => "RECITATION",
        _ => "STOP",
    }
}

fn usage_to_gemini(usage: &Value) -> Option<Value> {
    let object = usage.as_object()?;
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
    let total = object
        .get("total_tokens")
        .or_else(|| object.get("totalTokens"))
        .and_then(as_u64)
        .unwrap_or(prompt + completion);
    let mut metadata = Map::new();
    metadata.insert("promptTokenCount".to_string(), json!(prompt));
    metadata.insert("candidatesTokenCount".to_string(), json!(completion));
    metadata.insert("totalTokenCount".to_string(), json!(total));
    let cached = object.get("cachedContentTokenCount").and_then(as_u64).or_else(|| {
        object
            .get("prompt_tokens_details")
            .and_then(Value::as_object)
            .and_then(|details| details.get("cached_tokens"))
            .and_then(as_u64)
    });
    if let Some(cached) = cached {
        metadata.insert("cachedContentTokenCount".to_string(), json!(cached));
    }
    Some(Value::Object(metadata))
}

fn message_parts(message: &Value) -> Vec<Value> {
    let mut parts = Vec::new();
    if let Some(reasoning) = message
        .get("reasoning_content")
        .or_else(|| message.get("reasoning"))
        .and_then(Value::as_str)
    {
        if !reasoning.is_empty() {
            parts.push(json!({"text": reasoning, "thought": true}));
        }
    }
    match message.get("content") {
        Some(Value::String(text)) if !text.is_empty() => parts.push(json!({"text": text})),
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        parts.push(json!({"text": text}));
                    }
                }
            }
        }
        _ => {}
    }
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            let name = call.pointer("/function/name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let raw = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let args = serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({}));
            parts.push(json!({"functionCall": {"name": name, "args": args}}));
        }
    }
    if parts.is_empty() {
        parts.push(json!({"text": ""}));
    }
    parts
}

/// Translate a non-streaming OpenAI chat-completions response to Gemini format.
pub fn openai_to_gemini(model: &str, value: &Value) -> Value {
    let mut candidates = Vec::new();
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        for (position, choice) in choices.iter().enumerate() {
            let index = choice.get("index").and_then(as_u64).unwrap_or(position as u64);
            let message = choice
                .get("message")
                .or_else(|| choice.get("delta"))
                .unwrap_or(&Value::Null);
            let finish_reason = choice.get("finish_reason").and_then(Value::as_str);
            candidates.push(json!({
                "index": index,
                "content": {
                    "role": "model",
                    "parts": message_parts(message)
                },
                "finishReason": map_finish_reason(finish_reason)
            }));
        }
    }
    let mut root = Map::new();
    root.insert("candidates".to_string(), Value::Array(candidates));
    if let Some(usage) = value.get("usage").and_then(usage_to_gemini) {
        root.insert("usageMetadata".to_string(), usage);
    }
    let model_version = value.get("model").and_then(Value::as_str).unwrap_or(model);
    root.insert("modelVersion".to_string(), json!(model_version));
    if let Some(id) = value.get("id").and_then(Value::as_str) {
        root.insert("responseId".to_string(), json!(id));
    }
    Value::Object(root)
}

#[derive(Default)]
struct ToolCallAccum {
    id: String,
    name: String,
    arguments: String,
}

struct GeminiStreamState {
    model: String,
    tool_calls: BTreeMap<u64, ToolCallAccum>,
    usage: Option<Value>,
    finish_reason: Option<String>,
    finish_emitted: bool,
    emitted_any: bool,
}

impl GeminiStreamState {
    fn new(model: &str) -> Self {
        GeminiStreamState {
            model: model.to_string(),
            tool_calls: BTreeMap::new(),
            usage: None,
            finish_reason: None,
            finish_emitted: false,
            emitted_any: false,
        }
    }

    fn text_chunk(&self, text: &str, thought: bool) -> Value {
        let mut part = Map::new();
        part.insert("text".to_string(), json!(text));
        if thought {
            part.insert("thought".to_string(), json!(true));
        }
        json!({
            "candidates": [{
                "content": {"role": "model", "parts": [Value::Object(part)]},
                "index": 0
            }],
            "modelVersion": self.model
        })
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
            if let Some(reasoning) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
            {
                if !reasoning.is_empty() {
                    self.emitted_any = true;
                    output.push(self.text_chunk(reasoning, true));
                }
            }
            if let Some(content) = delta.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    self.emitted_any = true;
                    output.push(self.text_chunk(content, false));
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
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        if !id.is_empty() {
                            entry.id = id.to_string();
                        }
                    }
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
        if self.finish_emitted {
            return Vec::new();
        }
        if !self.emitted_any && self.finish_reason.is_none() && self.tool_calls.is_empty() && self.usage.is_none() {
            self.finish_emitted = true;
            return Vec::new();
        }
        self.finish_emitted = true;
        let mut parts = Vec::new();
        let tool_calls = std::mem::take(&mut self.tool_calls);
        for (_, call) in tool_calls {
            if call.name.is_empty() {
                continue;
            }
            let args = serde_json::from_str::<Value>(&call.arguments).unwrap_or_else(|_| json!({}));
            parts.push(json!({"functionCall": {"name": call.name, "args": args}}));
        }
        let reason = if !parts.is_empty() {
            self.finish_reason.as_deref().unwrap_or("tool_calls")
        } else {
            self.finish_reason.as_deref().unwrap_or("stop")
        };
        let mut candidate = Map::new();
        candidate.insert("index".to_string(), json!(0));
        candidate.insert("content".to_string(), json!({"role": "model", "parts": parts}));
        candidate.insert("finishReason".to_string(), json!(map_finish_reason(Some(reason))));
        let mut chunk = Map::new();
        chunk.insert("candidates".to_string(), Value::Array(vec![Value::Object(candidate)]));
        chunk.insert("modelVersion".to_string(), json!(self.model));
        if let Some(usage) = self.usage.take().and_then(|value| usage_to_gemini(&value)) {
            chunk.insert("usageMetadata".to_string(), usage);
        }
        vec![Value::Object(chunk)]
    }
}

struct GeminiSseStream {
    inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
    buffer: Vec<u8>,
    state: GeminiStreamState,
    pending: VecDeque<Bytes>,
    failed: Option<std::io::Error>,
    done: bool,
}

impl GeminiSseStream {
    fn new(inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>, model: &str) -> Self {
        GeminiSseStream {
            inner,
            buffer: Vec::new(),
            state: GeminiStreamState::new(model),
            pending: VecDeque::new(),
            failed: None,
            done: false,
        }
    }

    fn emit(&mut self, value: Value) {
        if let Ok(json) = serde_json::to_string(&value) {
            self.pending.push_back(Bytes::from(format!("data: {json}\n\n")));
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
        if trimmed.is_empty() || trimmed.starts_with(':') {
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

impl Stream for GeminiSseStream {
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
                Poll::Ready(Some(Ok(chunk))) => {
                    this.feed(&chunk);
                }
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

fn stream_response(stream: GeminiSseStream) -> Response {
    let mapped = stream.map(|result| result.map_err(std::io::Error::other));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(mapped))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn estimate_tokens(body: &Value) -> u64 {
    fn count(value: &Value) -> usize {
        match value {
            Value::String(text) => text.chars().count(),
            Value::Array(items) => items.iter().map(count).sum(),
            Value::Object(object) => object.values().map(count).sum(),
            _ => 0,
        }
    }
    let chars = count(body) as u64;
    chars.div_ceil(4).max(1)
}

pub async fn generate(State(state): State<AppState>, request: Request) -> Response {
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or("").to_string();
    let rest = path.strip_prefix("/v1beta/models/").unwrap_or("");
    let Some((model, action)) = rest.rsplit_once(':') else {
        return gemini_error(StatusCode::NOT_FOUND, "missing model action");
    };
    if model.is_empty() {
        return gemini_error(StatusCode::BAD_REQUEST, "missing model");
    }
    if action == "countTokens" {
        let headers = request.headers().clone();
        let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return gemini_error(
                    StatusCode::BAD_REQUEST,
                    &format!("failed to read request body: {error}"),
                )
            }
        };
        let body = match decode_request_body(&headers, &body) {
            Ok(decoded) => decoded,
            Err(error) => return gemini_error(StatusCode::BAD_REQUEST, &error),
        };
        let value = serde_json::from_slice::<Value>(&body).unwrap_or_else(|_| json!({}));
        return json_response(StatusCode::OK, json!({"totalTokens": estimate_tokens(&value)}));
    }
    let streaming = action == "streamGenerateContent";
    if action != "generateContent" && !streaming {
        return gemini_error(StatusCode::NOT_FOUND, &format!("unsupported Gemini action: {action}"));
    }
    let sse = streaming && query.split('&').any(|part| part.eq_ignore_ascii_case("alt=sse"));
    let headers = request.headers().clone();
    let body = match to_bytes(request.into_body(), MAX_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return gemini_error(
                StatusCode::BAD_REQUEST,
                &format!("failed to read request body: {error}"),
            )
        }
    };
    let body = match decode_request_body(&headers, &body) {
        Ok(decoded) => decoded,
        Err(error) => return gemini_error(StatusCode::BAD_REQUEST, &error),
    };
    let session = extract_session(&headers, &body);
    let upstream_session = crate::session::upstream_session_id(session.as_deref());
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return gemini_error(StatusCode::BAD_REQUEST, &format!("invalid JSON body: {error}")),
    };
    let upstream_model = state.config().map_model(model).to_string();
    let upstream_body = match gemini_to_openai(&upstream_model, &value, streaming) {
        Ok(value) => value,
        Err(message) => return gemini_error(StatusCode::BAD_REQUEST, &message),
    };
    let upstream_bytes = serde_json::to_vec(&upstream_body).unwrap_or_default();

    let account_ids = state.config().account_ids_for_model(&upstream_model);
    let ordered = state
        .pool
        .order_ids_with_session(&account_ids, &upstream_model, session.as_deref());
    if ordered.is_empty() {
        return gemini_error(
            StatusCode::SERVICE_UNAVAILABLE,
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
                    if sse {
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
                                    last_error = Some(gemini_error(status_code, &message));
                                    continue;
                                }
                                return gemini_error(status_code, &message);
                            }
                        };
                        let inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>> =
                            if state.config().features.usage {
                                Box::pin(
                                    UsageTapStream::new(stream, Some(state.pool.clone()), account_id.clone())
                                        .with_context(upstream_model.clone(), "gemini"),
                                )
                            } else {
                                stream
                            };
                        let converted = GeminiSseStream::new(inner, model);
                        return stream_response(converted);
                    }
                    let buffered = response.bytes().await.unwrap_or_default();
                    if state.config().features.usage {
                        record_usage_body_event(&state.pool, &account_id, &buffered, &upstream_model, "gemini");
                    }
                    if streaming {
                        let chunks = sse_body_to_gemini_chunks(model, &buffered);
                        return json_response(StatusCode::OK, Value::Array(chunks));
                    }
                    let upstream_json: Value = match serde_json::from_slice(&buffered) {
                        Ok(value) => value,
                        Err(_) => return gemini_error(StatusCode::BAD_GATEWAY, "upstream returned invalid JSON"),
                    };
                    let converted = openai_to_gemini(model, &upstream_json);
                    return json_response(StatusCode::OK, converted);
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
                    last_error = Some(gemini_error_from_upstream(status, &upstream_error));
                    continue;
                }
                return gemini_error_from_upstream(status, &upstream_error);
            }
            Err(error) => {
                let info = FailureInfo {
                    status: 502,
                    retry_after_ms: None,
                    body: error.to_string(),
                    message: None,
                };
                let classification = state.pool.record_failure(&account_id, &upstream_model, &info);
                last_error = Some(gemini_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream transport error: {error}"),
                ));
                if classification.is_some() {
                    continue;
                }
                return last_error
                    .take()
                    .unwrap_or_else(|| gemini_error(StatusCode::BAD_GATEWAY, "upstream error"));
            }
        }
    }
    last_error.unwrap_or_else(|| {
        gemini_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "no healthy Command Code account available",
        )
    })
}

pub async fn models(State(state): State<AppState>) -> Response {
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
                if id.is_empty() {
                    continue;
                }
                let display = item
                    .pointer("/display/label")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("name").and_then(Value::as_str))
                    .unwrap_or(id);
                let mut entry = Map::new();
                entry.insert("name".to_string(), json!(format!("models/{id}")));
                entry.insert("displayName".to_string(), json!(display));
                entry.insert(
                    "supportedGenerationMethods".to_string(),
                    json!(["generateContent", "streamGenerateContent", "countTokens"]),
                );
                if let Some(context) = item
                    .get("context_length")
                    .or_else(|| item.get("contextWindow"))
                    .and_then(as_u64)
                {
                    entry.insert("inputTokenLimit".to_string(), json!(context));
                }
                models.push(Value::Object(entry));
            }
            json_response(StatusCode::OK, json!({"models": models}))
        }
        Err(response) => {
            let status = response.status();
            let body = to_bytes(response.into_body(), MAX_REQUEST_BYTES)
                .await
                .unwrap_or_default();
            gemini_error_from_upstream(status, &body)
        }
    }
}

fn sse_body_to_gemini_chunks(model: &str, body: &[u8]) -> Vec<Value> {
    let mut state = GeminiStreamState::new(model);
    let mut chunks = Vec::new();
    let mut processed = false;
    for line in body.split(|byte| *byte == b'\n') {
        let trimmed = std::str::from_utf8(line).map(str::trim).unwrap_or("");
        if trimmed.is_empty() || trimmed.starts_with(':') {
            continue;
        }
        let payload = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(payload) {
            processed = true;
            chunks.extend(state.process_chunk(&value));
        }
    }
    if !processed {
        if let Ok(value) = serde_json::from_slice::<Value>(body) {
            chunks.extend(state.process_chunk(&value));
        }
    }
    chunks.extend(state.finish_chunks());
    chunks
}
