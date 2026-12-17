use axum::http::HeaderMap;
use serde_json::Value;

const HEADER_NAMES: &[&str] = &[
    "x-fleet-session",
    "x-session-id",
    "x-conversation-id",
    "x-session-affinity",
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

fn clean(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(200).collect())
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
