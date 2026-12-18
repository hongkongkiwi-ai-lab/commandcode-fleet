use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::Value;

pub type BoxByteStream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

const PEEK_TIMEOUT_MS: u64 = 300;
const PEEK_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone)]
pub struct StreamError {
    pub message: String,
    pub status: u16,
}

struct PrefixedStream {
    prefix: VecDeque<Bytes>,
    rest: BoxByteStream,
}

impl Stream for PrefixedStream {
    type Item = reqwest::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(chunk) = self.prefix.pop_front() {
            return Poll::Ready(Some(Ok(chunk)));
        }
        self.rest.as_mut().poll_next(cx)
    }
}

fn parse_status(payload: &str) -> u16 {
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return 502;
    };
    let candidates = [
        value.pointer("/error/statusCode"),
        value.pointer("/error/status"),
        value.pointer("/error/status_code"),
        value.pointer("/statusCode"),
        value.pointer("/status"),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(code) = candidate.as_u64() {
            if (400..=599).contains(&code) {
                return code as u16;
            }
        }
    }
    502
}

fn inspect_text(text: &str) -> Option<Option<StreamError>> {
    // Some(false) => content seen; Some(Some(err)) => error; None => need more data.
    let mut saw_event_error = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("event:") {
            if lower.contains("error") {
                saw_event_error = true;
            }
            continue;
        }
        let payload = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        match serde_json::from_str::<Value>(payload) {
            Ok(value) => {
                let is_error = value.get("type").and_then(Value::as_str) == Some("error")
                    || value.get("error").is_some()
                    || saw_event_error;
                if is_error {
                    return Some(Some(StreamError {
                        message: payload.to_string(),
                        status: parse_status(payload),
                    }));
                }
                return Some(None);
            }
            Err(_) => {
                if saw_event_error {
                    return Some(Some(StreamError {
                        message: payload.to_string(),
                        status: 502,
                    }));
                }
            }
        }
    }
    None
}

fn inspect_buffer(buffer: &[u8], require_newline: bool) -> Option<Option<StreamError>> {
    let text = String::from_utf8_lossy(buffer);
    if require_newline {
        let index = text.rfind('\n')?;
        inspect_text(&text[..index])
    } else {
        inspect_text(&text)
    }
}

/// Peek the first event/line of a streaming upstream response so an immediate
/// in-stream error can still rotate to another account before headers are sent.
pub async fn peek_stream(mut stream: BoxByteStream) -> Result<BoxByteStream, StreamError> {
    let mut prefix = VecDeque::new();
    let mut buffer = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(PEEK_TIMEOUT_MS);
    loop {
        if let Some(decision) = inspect_buffer(&buffer, true) {
            match decision {
                Some(error) => return Err(error),
                None => break,
            }
        }
        if buffer.len() >= PEEK_MAX_BYTES {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                buffer.extend_from_slice(&chunk);
                prefix.push_back(chunk);
            }
            Ok(Some(Err(error))) => {
                return Err(StreamError {
                    message: error.to_string(),
                    status: 502,
                })
            }
            Ok(None) => {
                if let Some(Some(error)) = inspect_buffer(&buffer, false) {
                    return Err(error);
                }
                break;
            }
            Err(_) => break,
        }
    }
    if prefix.is_empty() {
        Ok(stream)
    } else {
        Ok(Box::pin(PrefixedStream { prefix, rest: stream }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes_stream(chunks: Vec<&'static str>) -> BoxByteStream {
        Box::pin(futures_util::stream::iter(
            chunks
                .into_iter()
                .map(|chunk| Ok(Bytes::from_static(chunk.as_bytes())))
                .collect::<Vec<_>>(),
        ))
    }

    #[tokio::test]
    async fn passes_healthy_stream_and_preserves_prefix() {
        let stream = bytes_stream(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        let mut stream = peek_stream(stream).await.expect("healthy");
        let mut collected = String::new();
        while let Some(chunk) = stream.next().await {
            collected.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert!(collected.contains("hi"));
        assert!(collected.contains("[DONE]"));
    }

    #[tokio::test]
    async fn detects_error_event() {
        let stream = bytes_stream(vec![
            "data: {\"type\":\"error\",\"error\":{\"code\":\"RATE_LIMITED\",\"status\":429}}\n\n",
        ]);
        let error = match peek_stream(stream).await {
            Err(error) => error,
            Ok(_) => panic!("error event should fail peeking"),
        };
        assert_eq!(error.status, 429);
        assert!(error.message.contains("RATE_LIMITED"));
    }
}
