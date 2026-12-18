use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::{json, Value};

use crate::config::ModelPrice;

#[derive(Default)]
struct Bucket {
    requests: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    reasoning_tokens: u64,
    estimated_cost_usd: f64,
}

impl Bucket {
    fn add(&mut self, event: &Value, pricing: &HashMap<String, ModelPrice>) {
        fn amount(event: &Value, key: &str) -> u64 {
            event.get(key).and_then(Value::as_u64).unwrap_or(0)
        }
        let input = amount(event, "input_tokens");
        let output = amount(event, "output_tokens");
        let cache = amount(event, "cache_read_tokens");
        let reasoning = amount(event, "reasoning_tokens");
        self.requests = self.requests.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(reasoning);
        let model = event
            .get("model")
            .and_then(Value::as_str)
            .and_then(|model| pricing.get(model));
        if let Some(price) = model {
            let cache_price = price.cache_read_per_million.unwrap_or(price.input_per_million);
            let (output_tokens, reasoning_tokens_billed) = match price.reasoning_per_million {
                Some(_) => (output.saturating_sub(reasoning), reasoning),
                None => (output, 0),
            };
            let reasoning_price = price.reasoning_per_million.unwrap_or(price.output_per_million);
            self.estimated_cost_usd += (input as f64 / 1_000_000.0) * price.input_per_million
                + (output_tokens as f64 / 1_000_000.0) * price.output_per_million
                + (reasoning_tokens_billed as f64 / 1_000_000.0) * reasoning_price
                + (cache as f64 / 1_000_000.0) * cache_price;
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "requests": self.requests,
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_read_tokens": self.cache_read_tokens,
            "reasoning_tokens": self.reasoning_tokens,
            "estimated_cost_usd": (self.estimated_cost_usd * 1_000_000.0).round() / 1_000_000.0
        })
    }
}

fn map_json(map: &BTreeMap<String, Bucket>) -> Value {
    let mut object = serde_json::Map::new();
    for (key, bucket) in map {
        object.insert(key.clone(), bucket.to_json());
    }
    Value::Object(object)
}

/// Summarize a usage events JSONL file (`events.jsonl`) by account, model and mode.
pub fn summarize_events_file(path: &Path) -> Result<Value, String> {
    summarize_events_file_with_pricing(path, &HashMap::new())
}

pub fn summarize_events_file_with_pricing(path: &Path, pricing: &HashMap<String, ModelPrice>) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|error| format!("events file not found or unreadable ({}): {error}", path.display()))?;
    let mut events = 0u64;
    let mut invalid = 0u64;
    let mut totals = Bucket::default();
    let mut accounts: BTreeMap<String, Bucket> = BTreeMap::new();
    let mut models: BTreeMap<String, Bucket> = BTreeMap::new();
    let mut modes: BTreeMap<String, Bucket> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            invalid += 1;
            continue;
        };
        if event.get("type").and_then(Value::as_str) != Some("usage") {
            continue;
        }
        events += 1;
        totals.add(&event, pricing);
        let account = event
            .get("account")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown");
        let model = event
            .get("model")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown");
        let mode = event
            .get("mode")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown");
        accounts.entry(account.to_string()).or_default().add(&event, pricing);
        models.entry(model.to_string()).or_default().add(&event, pricing);
        modes.entry(mode.to_string()).or_default().add(&event, pricing);
    }
    Ok(json!({
        "file": path.display().to_string(),
        "events": events,
        "invalid_lines": invalid,
        "totals": totals.to_json(),
        "accounts": map_json(&accounts),
        "models": map_json(&models),
        "modes": map_json(&modes)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_events_and_estimates_cost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"usage\",\"account\":\"main\",\"model\":\"m\",\"mode\":\"proxy\",\"input_tokens\":1000000,\"output_tokens\":500000}\n",
        )
        .unwrap();
        let mut pricing = HashMap::new();
        pricing.insert(
            "m".to_string(),
            ModelPrice {
                input_per_million: 2.0,
                output_per_million: 4.0,
                cache_read_per_million: None,
                reasoning_per_million: None,
            },
        );
        let summary = summarize_events_file_with_pricing(&path, &pricing).unwrap();
        assert_eq!(summary["events"], 1);
        assert_eq!(summary["accounts"]["main"]["requests"], 1);
        assert_eq!(summary["totals"]["estimated_cost_usd"], 4.0);
    }
}
