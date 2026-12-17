use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;

const HOUR_MS: u64 = 60 * 60 * 1000;
const DAY_MS: u64 = 24 * HOUR_MS;
const MAX_COOLDOWN_MS: u64 = 31 * DAY_MS;

#[derive(Debug, Clone)]
pub struct FailureInfo {
    pub status: u16,
    pub retry_after_ms: Option<u64>,
    pub body: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Disable,
    /// The account is healthy, but this model is gated by the account's plan.
    ModelBlock,
    Quota,
    Cooldown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub kind: Kind,
    pub reason: String,
    pub until_ms: u64,
    pub message: String,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|dur| dur.as_millis() as u64)
        .unwrap_or(0)
}

pub fn redact_message(value: &str) -> String {
    let mut output = value.to_string();
    if let Ok(re) = Regex::new(r"user_[A-Za-z0-9]+") {
        output = re.replace_all(&output, "user_***").to_string();
    }
    if let Ok(re) = Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._-]+") {
        output = re.replace_all(&output, "Bearer ***").to_string();
    }
    output.chars().take(500).collect()
}

fn parse_json_body(body: &str) -> Option<Value> {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&trimmed[start..=end]).ok()
}

fn walk_find<'a>(value: &'a Value, key: &str, depth: usize) -> Option<&'a Value> {
    if depth > 6 {
        return None;
    }
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(key) {
                if found.is_object() {
                    return Some(found);
                }
            }
            for entry in map.values() {
                if let Some(found) = walk_find(entry, key, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for entry in items {
                if let Some(found) = walk_find(entry, key, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn json_string(value: &Value, pointer: &str) -> Option<String> {
    value.pointer(pointer).and_then(Value::as_str).map(str::to_string)
}

fn bound_future(ms: u64, now: u64) -> Option<u64> {
    if ms <= now {
        return None;
    }
    let delta = ms - now;
    if delta > MAX_COOLDOWN_MS {
        Some(now + MAX_COOLDOWN_MS)
    } else {
        Some(ms)
    }
}

fn parse_reset_at(text: &str, rate_limit: Option<&Value>, now: u64) -> Option<u64> {
    if let Some(value) = rate_limit.and_then(|rl| rl.get("reset")) {
        let raw = value
            .as_f64()
            .or_else(|| value.as_str().and_then(|s| s.parse::<f64>().ok()));
        if let Some(raw) = raw {
            if raw.is_finite() && raw > 0.0 {
                let ms = if raw > 1e12 { raw } else { raw * 1000.0 } as u64;
                if let Some(bounded) = bound_future(ms, now) {
                    return Some(bounded);
                }
            }
        }
    }
    static ISO_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)\b").unwrap()
    });
    if let Some(caps) = ISO_RE.captures(text) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(caps.get(1).unwrap().as_str()) {
            let ms = dt.with_timezone(&Utc).timestamp_millis() as u64;
            if let Some(bounded) = bound_future(ms, now) {
                return Some(bounded);
            }
        }
    }
    static EPOCH_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:resets?[_-]?(?:at|in)|resetAt|reset_at)["']?\s*[:=]\s*["']?(\d{10,13})"#).unwrap()
    });
    if let Some(caps) = EPOCH_RE.captures(text) {
        if let Ok(raw) = caps.get(1).unwrap().as_str().parse::<u64>() {
            let ms = if raw > 1_000_000_000_000 { raw } else { raw * 1000 };
            if let Some(bounded) = bound_future(ms, now) {
                return Some(bounded);
            }
        }
    }
    static RELATIVE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)resets?\s+in\s+(\d+)\s*(d|day|days|h|hour|hours|m|min|minute|minutes)\b").unwrap()
    });
    if let Some(caps) = RELATIVE_RE.captures(text) {
        if let Ok(amount) = caps.get(1).unwrap().as_str().parse::<u64>() {
            let unit = caps.get(2).unwrap().as_str().to_ascii_lowercase();
            let factor = if unit.starts_with('d') {
                DAY_MS
            } else if unit.starts_with('h') {
                HOUR_MS
            } else {
                60_000
            };
            let ms = now.saturating_add(amount.saturating_mul(factor));
            if let Some(bounded) = bound_future(ms, now) {
                return Some(bounded);
            }
        }
    }
    None
}

pub fn detect_window(text: &str, rate_limit: Option<&Value>) -> String {
    if let Some(explicit) = rate_limit.and_then(|rl| rl.get("window")).and_then(Value::as_str) {
        let lower = explicit.to_ascii_lowercase();
        if lower == "fivehour" || lower == "five_hour" || lower == "5h" {
            return "five_hour".to_string();
        }
        if lower == "weekly" || lower == "week" {
            return "weekly".to_string();
        }
        if lower == "daily" || lower == "day" {
            return "daily".to_string();
        }
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("usage limit for your plan") {
        return if lower.contains("weekly") {
            "weekly"
        } else {
            "five_hour"
        }
        .to_string();
    }
    if lower.contains("weekly") || lower.contains("7-day") || lower.contains("7 day") || lower.contains("seven-day") {
        return "weekly".to_string();
    }
    if lower.contains("5-hour")
        || lower.contains("5 hour")
        || lower.contains("five-hour")
        || lower.contains("five hour")
        || lower.contains("rolling 5")
        || lower.contains("5h")
    {
        return "five_hour".to_string();
    }
    if lower.contains("daily") || lower.contains("24-hour") || lower.contains("24 hour") || lower.contains("24h") {
        return "daily".to_string();
    }
    if lower.contains("monthly") || lower.contains("30-day") || lower.contains("billing period") {
        return "monthly".to_string();
    }
    if lower.contains("premium_credits_exhausted")
        || lower.contains("usage_exceeded")
        || lower.contains("insufficient credit")
        || lower.contains("insufficient quota")
        || lower.contains("insufficient balance")
        || lower.contains("spend cap")
        || lower.contains("credit limit")
        || lower.contains("extra usage")
        || lower.contains("top up")
    {
        return "billing".to_string();
    }
    "unknown".to_string()
}

pub fn duration_for(window: &str) -> u64 {
    match window {
        "five_hour" => 5 * HOUR_MS,
        "weekly" => 7 * DAY_MS,
        "daily" => DAY_MS,
        "monthly" | "billing" => 30 * DAY_MS,
        _ => 5 * HOUR_MS,
    }
}

fn looks_like_quota(lower: &str) -> bool {
    lower.contains("usage limit")
        || lower.contains("quota")
        || lower.contains("limit exhausted")
        || lower.contains("premium_credits_exhausted")
        || lower.contains("usage_exceeded")
        || lower.contains("insufficient credit")
        || lower.contains("insufficient quota")
        || lower.contains("insufficient balance")
        || lower.contains("spend cap")
        || lower.contains("spend_cap")
        || lower.contains("credit limit")
        || lower.contains("usage_not_included")
}

/// Classify a provider failure. Returns `None` when the failure is not
/// account-specific and should be surfaced unchanged.
pub fn classify_failure(info: &FailureInfo, now: u64) -> Option<Classification> {
    let parsed = parse_json_body(&info.body);
    let code = parsed
        .as_ref()
        .and_then(|value| json_string(value, "/error/code").or_else(|| json_string(value, "/code")))
        .unwrap_or_default();
    let parsed_message = parsed
        .as_ref()
        .and_then(|value| json_string(value, "/error/message").or_else(|| json_string(value, "/message")));
    let message_raw = info
        .message
        .clone()
        .or(parsed_message)
        .unwrap_or_else(|| info.body.clone());
    let text = format!("{message_raw}\n{}", info.body);
    let lower = text.to_ascii_lowercase();
    let message = redact_message(&message_raw);

    // Go-plan accounts have no Provider API access; that is not an account
    // failure — surface the upstream error instead of disabling the account.
    if lower.contains("upgrade_required")
        || lower.contains("doesn't include api access")
        || lower.contains("does not include api access")
    {
        return None;
    }

    let rate_limit = parsed.as_ref().and_then(|value| walk_find(value, "rateLimit", 0));
    let window = detect_window(&text, rate_limit);
    let code_upper = code.to_ascii_uppercase();
    if code_upper == "MODEL_NOT_IN_PLAN" || lower.contains("model_not_in_plan") || lower.contains("model not in plan") {
        return Some(Classification {
            kind: Kind::ModelBlock,
            reason: "model-not-in-plan".to_string(),
            until_ms: 0,
            message,
        });
    }
    let is_quota = code_upper == "QUOTA"
        || code_upper == "ACCOUNT_QUOTA"
        || info.status == 402
        || looks_like_quota(&lower)
        || (info.status == 429 && rate_limit.is_some());

    if is_quota {
        let reset = parse_reset_at(&text, rate_limit, now);
        let until = reset.unwrap_or_else(|| now.saturating_add(duration_for(&window)));
        return Some(Classification {
            kind: Kind::Quota,
            reason: window,
            until_ms: until,
            message,
        });
    }

    if info.status == 401
        || info.status == 403
        || code_upper == "PERMISSION"
        || code_upper == "AUTH"
        || code_upper == "INVALID_CREDENTIAL"
    {
        let reason = if code_upper == "PERMISSION" {
            "permission"
        } else if code_upper == "INVALID_CREDENTIAL" {
            "credential"
        } else {
            "auth"
        };
        return Some(Classification {
            kind: Kind::Disable,
            reason: reason.to_string(),
            until_ms: 0,
            message,
        });
    }

    if info.status == 429 || code == "RATE_LIMITED" || code == "RATE_LIMIT" {
        let reset = parse_reset_at(&text, rate_limit, now);
        let backoff = info
            .retry_after_ms
            .map(|ms| ms.clamp(1_000, MAX_COOLDOWN_MS))
            .unwrap_or(60_000);
        let until = reset.unwrap_or_else(|| now.saturating_add(backoff));
        return Some(Classification {
            kind: Kind::Cooldown,
            reason: "rate-limit".to_string(),
            until_ms: until,
            message,
        });
    }

    if info.status >= 500 || code_upper == "SERVER" {
        return Some(Classification {
            kind: Kind::Cooldown,
            reason: "server-error".to_string(),
            until_ms: now.saturating_add(60_000),
            message,
        });
    }

    None
}

pub fn parse_retry_after(value: &str, now: u64) -> Option<u64> {
    let trimmed = value.trim();
    if let Ok(seconds) = trimmed.parse::<f64>() {
        if seconds.is_finite() && seconds >= 0.0 {
            return Some((seconds * 1000.0) as u64);
        }
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let ms = dt.with_timezone(&Utc).timestamp_millis() as u64;
        if ms > now {
            return Some(ms - now);
        }
        return Some(0);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_quota_windows_and_resets() {
        let now = 1_800_000_000_000u64;
        let reset = (now + 3_600_000) / 1000;
        let info = FailureInfo {
            status: 429,
            retry_after_ms: None,
            body: format!(
                "{{\"error\":{{\"code\":\"RATE_LIMITED\",\"rateLimit\":{{\"window\":\"fiveHour\",\"reset\":{reset}}}}}}}"
            ),
            message: Some("usage limit for your plan".to_string()),
        };
        let classification = classify_failure(&info, now).expect("quota");
        assert_eq!(classification.kind, Kind::Quota);
        assert_eq!(classification.reason, "five_hour");
        assert_eq!(classification.until_ms, reset * 1000);

        let weekly = FailureInfo {
            status: 429,
            retry_after_ms: None,
            body: "{}".to_string(),
            message: Some("weekly usage limit".to_string()),
        };
        let c = classify_failure(&weekly, now).expect("weekly");
        assert_eq!(c.kind, Kind::Quota);
        assert_eq!(c.reason, "weekly");
        assert_eq!(c.until_ms, now + 7 * DAY_MS);
    }

    #[test]
    fn classifies_permission_and_quota_403() {
        let now = 1_800_000_000_000u64;
        let permission = FailureInfo {
            status: 403,
            retry_after_ms: None,
            body: "{\"error\":{\"code\":\"MODEL_NOT_IN_PLAN\",\"message\":\"Model not in plan\"}}".to_string(),
            message: None,
        };
        let c = classify_failure(&permission, now).expect("model block");
        assert_eq!(c.kind, Kind::ModelBlock);
        assert_eq!(c.reason, "model-not-in-plan");

        let premium = FailureInfo {
            status: 403,
            retry_after_ms: None,
            body: "PREMIUM_CREDITS_EXHAUSTED: top up".to_string(),
            message: None,
        };
        let c = classify_failure(&premium, now).expect("quota");
        assert_eq!(c.kind, Kind::Quota);
        assert_eq!(c.reason, "billing");

        let auth = FailureInfo {
            status: 401,
            retry_after_ms: None,
            body: "{\"error\":{\"code\":\"AUTH\",\"message\":\"invalid key\"}}".to_string(),
            message: None,
        };
        let c = classify_failure(&auth, now).expect("auth disable");
        assert_eq!(c.kind, Kind::Disable);
        assert_eq!(c.reason, "auth");
    }

    #[test]
    fn surfaces_non_failover_errors() {
        let now = 1_800_000_000_000u64;
        let bad = FailureInfo {
            status: 400,
            retry_after_ms: None,
            body: "bad request".to_string(),
            message: None,
        };
        assert!(classify_failure(&bad, now).is_none());

        let upgrade = FailureInfo {
            status: 403,
            retry_after_ms: None,
            body: "{\"error\":{\"code\":\"upgrade_required\",\"message\":\"Your Go plan doesn't include API access\"}}"
                .to_string(),
            message: None,
        };
        assert!(classify_failure(&upgrade, now).is_none());

        let burst = FailureInfo {
            status: 429,
            retry_after_ms: Some(5000),
            body: "too many requests".to_string(),
            message: None,
        };
        let c = classify_failure(&burst, now).expect("cooldown");
        assert_eq!(c.kind, Kind::Cooldown);
        assert_eq!(c.until_ms, now + 5_000);
    }
}
