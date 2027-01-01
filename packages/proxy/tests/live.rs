use std::env;
use std::time::Duration;

use commandcode_fleet_proxy::cli_headers;
use serde_json::{json, Value};

fn live_key() -> Option<String> {
    for name in ["COMMANDCODE_FLEET_LIVE_KEY", "COMMANDCODE_API_KEY"] {
        if let Ok(value) = env::var(name) {
            if !value.trim().is_empty() {
                return Some(value.trim().to_string());
            }
        }
    }
    env::var("HOME").ok().and_then(|home| {
        commandcode_fleet_proxy::config::read_cli_auth_key(&std::path::Path::new(&home).join(".commandcode/auth.json"))
    })
}

fn models_with_endpoint(value: &Value, endpoint: &str) -> Vec<String> {
    let Some(array) = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.get("models").and_then(Value::as_array))
    else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(|entry| {
            let supports = entry
                .get("supported_endpoints")
                .and_then(Value::as_array)
                .map(|endpoints| endpoints.iter().any(|item| item.as_str() == Some(endpoint)))
                .unwrap_or(false);
            if !supports {
                return None;
            }
            entry
                .get("id")
                .or_else(|| entry.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

fn preferred_chat_model(value: &Value) -> Option<String> {
    let mut models = models_with_endpoint(value, "/chat/completions");
    models.sort_by_key(|model| (!model.ends_with(":free"), model.clone()));
    models.into_iter().next()
}

async fn status_excerpt(response: reqwest::Response) -> (u16, String) {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let excerpt: String = text.chars().take(240).collect();
    (status, excerpt)
}

#[tokio::test]
async fn live_commandcode_endpoints() {
    if env::var("COMMANDCODE_FLEET_LIVE").ok().as_deref() != Some("1") {
        eprintln!("skipping live Command Code endpoint checks (set COMMANDCODE_FLEET_LIVE=1)");
        return;
    }
    let key =
        live_key().expect("COMMANDCODE_FLEET_LIVE_KEY, COMMANDCODE_API_KEY, or ~/.commandcode/auth.json required");
    let base = env::var("COMMANDCODE_FLEET_LIVE_BASE_URL").unwrap_or_else(|_| "https://api.commandcode.ai".to_string());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .expect("client");

    let models_response = cli_headers::apply(client.get(format!("{base}/provider/v1/models")).bearer_auth(&key))
        .send()
        .await
        .expect("models request");
    assert!(
        models_response.status().is_success(),
        "models endpoint failed: {}",
        models_response.status()
    );
    let models: Value = models_response.json().await.expect("models json");
    let chat_model = env::var("COMMANDCODE_FLEET_LIVE_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| preferred_chat_model(&models));
    let anthropic_models = models_with_endpoint(&models, "/messages");
    eprintln!(
        "live models payload ok; chat model: {chat_model:?}; anthropic candidates: {}",
        anthropic_models.len()
    );

    let usage_response = cli_headers::apply(client.get(format!("{base}/v1/usage/summary")).bearer_auth(&key))
        .send()
        .await
        .expect("usage summary request");
    assert!(
        usage_response.status().is_success(),
        "usage summary endpoint failed: {}",
        usage_response.status()
    );

    if let Some(model) = chat_model {
        let chat_body = json!({
            "model": model,
            "messages": [{"role": "user", "content": "Reply with the single word: pong"}],
            "max_tokens": 8,
            "stream": false,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "ping",
                    "description": "Return pong",
                    "parameters": {"type": "object", "properties": {}}
                }
            }]
        });
        let chat_response = cli_headers::apply(
            client
                .post(format!("{base}/provider/v1/chat/completions"))
                .header(
                    commandcode_fleet_proxy::session::UPSTREAM_SESSION_HEADER,
                    "fleet-live-chat",
                )
                .bearer_auth(&key)
                .json(&chat_body),
        )
        .send()
        .await
        .expect("chat request");
        let chat_status = chat_response.status();
        let chat_text = chat_response.text().await.unwrap_or_default();
        eprintln!(
            "live chat+tools status: {chat_status}; body: {}",
            chat_text.chars().take(300).collect::<String>()
        );
        assert!(chat_status.is_success(), "chat/tools request failed: {chat_status}");

        let stream_body = json!({
            "model": model,
            "messages": [{"role": "user", "content": "Reply with the single word: pong"}],
            "max_tokens": 8,
            "stream": true
        });
        let stream_response = cli_headers::apply(
            client
                .post(format!("{base}/provider/v1/chat/completions"))
                .header(
                    commandcode_fleet_proxy::session::UPSTREAM_SESSION_HEADER,
                    "fleet-live-stream",
                )
                .bearer_auth(&key)
                .json(&stream_body),
        )
        .send()
        .await
        .expect("stream request");
        let stream_status = stream_response.status();
        let stream_text = stream_response.text().await.unwrap_or_default();
        eprintln!("live stream status: {stream_status}; bytes: {}", stream_text.len());
        assert!(stream_status.is_success(), "stream request failed: {stream_status}");
        assert!(!stream_text.trim().is_empty(), "stream response was empty");

        let embeddings = cli_headers::apply(
            client
                .post(format!("{base}/provider/v1/embeddings"))
                .bearer_auth(&key)
                .json(&json!({"model": model, "input": "hi"})),
        )
        .send()
        .await
        .expect("embeddings probe");
        let (embed_status, embed_excerpt) = status_excerpt(embeddings).await;
        eprintln!("live embeddings probe: {embed_status} {embed_excerpt}");
    } else {
        eprintln!("no chat-completions model advertised; skipping chat/tools/stream/embeddings checks");
    }

    let anthropic_model = anthropic_models.first().cloned();
    let mut anthropic_available = false;
    if let Some(model) = anthropic_model.clone() {
        let messages_body = json!({
            "model": model,
            "messages": [{"role": "user", "content": "Reply with the single word: pong"}],
            "max_tokens": 8
        });
        let messages_response = cli_headers::apply(
            client
                .post(format!("{base}/provider/v1/messages"))
                .header(
                    commandcode_fleet_proxy::session::UPSTREAM_SESSION_HEADER,
                    "fleet-live-messages",
                )
                .bearer_auth(&key)
                .json(&messages_body),
        )
        .send()
        .await
        .expect("messages request");
        let messages_status = messages_response.status();
        let messages_text = messages_response.text().await.unwrap_or_default();
        eprintln!(
            "live anthropic messages status: {messages_status}; model: {model}; body: {}",
            messages_text.chars().take(240).collect::<String>()
        );
        if messages_status.is_success() {
            anthropic_available = true;
        } else if messages_status.as_u16() == 403
            && (messages_text.contains("MODEL_NOT_IN_PLAN") || messages_text.contains("permission_error"))
        {
            eprintln!("anthropic model is plan-blocked on this account; skipping success assertion");
        } else {
            panic!("anthropic messages request failed: {messages_status}");
        }
    }

    if let Some(model) = anthropic_model {
        let count_tokens = cli_headers::apply(
            client
                .post(format!("{base}/provider/v1/messages/count_tokens"))
                .bearer_auth(&key)
                .json(&json!({
                    "model": model,
                    "messages": [{"role": "user", "content": "hi"}]
                })),
        )
        .send()
        .await
        .expect("count_tokens probe");
        let (count_status, count_excerpt) = status_excerpt(count_tokens).await;
        eprintln!("live count_tokens probe (model available={anthropic_available}): {count_status} {count_excerpt}");
    }
}
