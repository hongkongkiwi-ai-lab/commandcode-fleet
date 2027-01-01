use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use serde_json::Value;

pub const UPSTREAM_SESSION_HEADER: &str = "CommandCode-Session-Id";

const HEADER_NAMES: &[&str] = &[
    "commandcode-session-id",
    "x-fleet-session",
    "x-claude-code-session-id",
    "x-session-id",
    "session-id",
    "session_id",
    "x-session-affinity",
    "x-deepseek-harness-session-id",
    "agent-session-id",
    "x-client-session-id",
    "x-conversation-id",
    "x-opencode-session",
];
const JSON_POINTERS: &[&str] = &[
    "/session_id",
    "/sessionId",
    "/conversation_id",
    "/conversationId",
    "/metadata/session_id",
    "/metadata/sessionId",
    "/params/session_id",
    "/params/sessionId",
    "/config/session_id",
    "/config/sessionId",
    "/client/session_id",
];

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);

fn clean(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn upstream_session_id(session: Option<&str>) -> String {
    if let Some(id) = session.and_then(clean) {
        return id;
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let seq = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("fleet-{millis}-{seq}")
}

pub fn extract_session_from_value(value: &Value) -> Option<String> {
    for pointer in JSON_POINTERS {
        if let Some(text) = value.pointer(pointer).and_then(Value::as_str) {
            if let Some(clean) = clean(text) {
                return Some(clean);
            }
        }
    }
    None
}

/// Extract a conversation/session affinity key from headers or a JSON body.
pub fn extract_session(headers: &HeaderMap, body: &[u8]) -> Option<String> {
    for name in HEADER_NAMES {
        if let Some(text) = headers.get(*name).and_then(|value| value.to_str().ok()) {
            if let Some(clean) = clean(text) {
                return Some(clean);
            }
        }
    }
    if body.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    extract_session_from_value(&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn prefers_commandcode_session_id_and_accepts_agent_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-session-id", HeaderValue::from_static("opencode-1"));
        assert_eq!(extract_session(&headers, b"").as_deref(), Some("opencode-1"));

        headers.insert("CommandCode-Session-Id", HeaderValue::from_static("cc-session-1"));
        assert_eq!(extract_session(&headers, b"").as_deref(), Some("cc-session-1"));

        let mut claude_headers = HeaderMap::new();
        claude_headers.insert("X-Claude-Code-Session-Id", HeaderValue::from_static("claude-1"));
        assert_eq!(extract_session(&claude_headers, b"").as_deref(), Some("claude-1"));
    }

    #[test]
    fn synthesizes_unique_ascii_fallback_when_missing_or_invalid() {
        let a = upstream_session_id(None);
        let b = upstream_session_id(None);
        assert!(a.starts_with("fleet-"));
        assert_ne!(a, b);
        assert!(a.len() <= 256);
        assert!(a.bytes().all(|byte| (0x20..=0x7e).contains(&byte)));

        let sanitized = upstream_session_id(Some("bad\nheader"));
        assert!(sanitized.starts_with("fleet-"));
        assert_eq!(upstream_session_id(Some("  stable-123  ")), "stable-123");
    }
}
