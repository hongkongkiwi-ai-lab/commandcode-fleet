use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use serde_json::{Map, Value};

use crate::config::Config;
use crate::pool::{Pool, UsageDelta};

const INPUT_KEYS: &[&str] = &["input_tokens", "prompt_tokens", "inputTokens", "promptTokenCount"];
const OUTPUT_KEYS: &[&str] = &[
    "output_tokens",
    "completion_tokens",
    "outputTokens",
    "candidatesTokenCount",
];
const CACHE_KEYS: &[&str] = &[
    "cache_read_input_tokens",
    "cache_read_tokens",
    "cached_tokens",
    "cachedContentTokenCount",
];
const REASONING_KEYS: &[&str] = &["reasoning_tokens", "reasoningTokens", "thoughtsTokenCount"];

#[derive(Debug, Clone, Default)]
pub struct UsageAccumulator {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    reasoning_tokens: u64,
    seen: bool,
}

fn as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().filter(|n| *n >= 0).map(|n| n as u64))
            .or_else(|| number.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as u64)),
        _ => None,
    }
}

fn field(object: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(value) = object.get(*key).and_then(as_u64) {
            return Some(value);
        }
    }
    None
}

fn nested_field(object: &Map<String, Value>, parent: &str, keys: &[&str]) -> Option<u64> {
    object
        .get(parent)
        .and_then(Value::as_object)
        .and_then(|nested| field(nested, keys))
}

fn merge_object(object: &Map<String, Value>, acc: &mut UsageAccumulator) {
    let input = field(object, INPUT_KEYS);
    let output = field(object, OUTPUT_KEYS);
    let cache = field(object, CACHE_KEYS)
        .or_else(|| nested_field(object, "inputTokenDetails", &["cacheReadTokens", "cache_read_tokens"]))
        .or_else(|| nested_field(object, "input_tokens_details", &["cached_tokens", "cacheReadTokens"]))
        .or_else(|| nested_field(object, "prompt_tokens_details", &["cached_tokens"]));
    let reasoning = field(object, REASONING_KEYS)
        .or_else(|| nested_field(object, "outputTokenDetails", &["reasoningTokens", "reasoning_tokens"]))
        .or_else(|| {
            nested_field(
                object,
                "output_tokens_details",
                &["reasoning_tokens", "reasoningTokens"],
            )
        })
        .or_else(|| nested_field(object, "completion_tokens_details", &["reasoning_tokens"]));

    if input.is_none() && output.is_none() && cache.is_none() && reasoning.is_none() {
        return;
    }
    if let Some(value) = input {
        acc.input_tokens = acc.input_tokens.max(value);
        acc.seen = true;
    }
    if let Some(value) = output {
        acc.output_tokens = acc.output_tokens.max(value);
        acc.seen = true;
    }
    if let Some(value) = cache {
        acc.cache_read_tokens = acc.cache_read_tokens.max(value);
        acc.seen = true;
    }
    if let Some(value) = reasoning {
        acc.reasoning_tokens = acc.reasoning_tokens.max(value);
        acc.seen = true;
    }
}

fn visit_value(value: &Value, acc: &mut UsageAccumulator) {
    match value {
        Value::Object(object) => {
            merge_object(object, acc);
            for child in object.values() {
                visit_value(child, acc);
            }
        }
        Value::Array(items) => {
            for child in items {
                visit_value(child, acc);
            }
        }
        _ => {}
    }
}

fn feed_json(acc: &mut UsageAccumulator, bytes: &[u8]) {
    if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
        visit_value(&value, acc);
    }
}

fn feed_line(acc: &mut UsageAccumulator, line: &[u8]) {
    let trimmed = match std::str::from_utf8(line) {
        Ok(text) => text.trim(),
        Err(_) => return,
    };
    if trimmed.is_empty() {
        return;
    }
    let payload = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
    if payload.is_empty() || payload == "[DONE]" {
        return;
    }
    feed_json(acc, payload.as_bytes());
}

impl UsageAccumulator {
    fn feed_body(&mut self, body: &[u8]) {
        if let Ok(value) = serde_json::from_slice::<Value>(body) {
            visit_value(&value, self);
            return;
        }
        for line in body.split(|byte| *byte == b'\n') {
            feed_line(self, line);
        }
    }

    pub fn into_delta(self) -> Option<UsageDelta> {
        if !self.seen {
            return None;
        }
        Some(UsageDelta {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            reasoning_tokens: self.reasoning_tokens,
        })
    }
}

/// Record usage from a completely buffered response body.
pub fn record_usage_body(pool: &Pool, account_id: &str, body: &[u8]) {
    record_usage_body_event(pool, account_id, body, "", "");
}

pub fn record_usage_body_event(pool: &Pool, account_id: &str, body: &[u8], model: &str, mode: &str) {
    let mut acc = UsageAccumulator::default();
    acc.feed_body(body);
    if let Some(delta) = acc.into_delta() {
        pool.record_usage_event(account_id, delta, model, mode);
    }
}

/// Transparent stream tap that records usage when the stream drains or is dropped.
pub struct UsageTapStream {
    inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
    pool: Option<Arc<Pool>>,
    account_id: String,
    model: String,
    mode: String,
    buffer: Vec<u8>,
    acc: UsageAccumulator,
    committed: bool,
}

impl UsageTapStream {
    pub fn new(
        inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
        pool: Option<Arc<Pool>>,
        account_id: String,
    ) -> Self {
        UsageTapStream {
            inner,
            pool,
            account_id,
            model: String::new(),
            mode: String::new(),
            buffer: Vec::new(),
            acc: UsageAccumulator::default(),
            committed: false,
        }
    }

    pub fn with_context(mut self, model: impl Into<String>, mode: impl Into<String>) -> Self {
        self.model = model.into();
        self.mode = mode.into();
        self
    }

    fn feed(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=position).collect();
            feed_line(&mut self.acc, &line[..line.len().saturating_sub(1)]);
        }
    }

    fn finish_tail(&mut self) {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            feed_line(&mut self.acc, &tail);
        }
    }

    fn commit(&mut self) {
        if self.committed {
            return;
        }
        self.committed = true;
        self.finish_tail();
        let acc = std::mem::take(&mut self.acc);
        if let Some(delta) = acc.into_delta() {
            if let Some(pool) = self.pool.as_ref() {
                pool.record_usage_event(&self.account_id, delta, &self.model, &self.mode);
            }
        }
    }
}

impl Stream for UsageTapStream {
    type Item = reqwest::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.feed(&chunk);
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(error))) => {
                this.commit();
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                this.commit();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for UsageTapStream {
    fn drop(&mut self) {
        self.commit();
    }
}

/// Poll `/v1/usage/summary` once for every configured account.
pub async fn poll_usage_once(config: &Config, pool: &Pool, client: &reqwest::Client) {
    let url = format!("{}/v1/usage/summary", config.base_url);
    for account in &config.accounts {
        let request = crate::cli_headers::apply(
            client
                .get(&url)
                .bearer_auth(account.resolve_key())
                .timeout(Duration::from_secs(30)),
        );
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                if let Ok(summary) = response.json::<Value>().await {
                    pool.record_usage_summary(&account.id, summary);
                }
            }
            Ok(response) => {
                eprintln!(
                    "[proxy] usage poll for {} returned HTTP {}",
                    account.id,
                    response.status().as_u16()
                );
            }
            Err(error) => {
                eprintln!("[proxy] usage poll for {} failed: {error}", account.id);
            }
        }
    }
}

/// Poll `/v1/usage/summary` for every account on a fixed interval.
pub fn spawn_usage_poller(
    config: Arc<Config>,
    pool: Arc<Pool>,
    client: reqwest::Client,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let seconds = config.usage_poll_interval_secs.max(5);
        let mut interval = tokio::time::interval(Duration::from_secs(seconds));
        loop {
            interval.tick().await;
            poll_usage_once(&config, &pool, &client).await;
        }
    })
}
