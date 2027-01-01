use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::Router;
use commandcode_fleet_proxy::config::{Account, Config, Features, KeySource};
use commandcode_fleet_proxy::native;
use commandcode_fleet_proxy::pool::Pool;
use commandcode_fleet_proxy::server::{app, AppState};
use commandcode_fleet_proxy::usage;
use serde_json::{json, Value};

fn test_config(base_url: String, accounts: Vec<Account>, features: Features) -> Config {
    Config {
        base_url,
        host: "127.0.0.1".to_string(),
        port: 0,
        http1: false,
        accounts,
        features,
        native_host: "127.0.0.1".to_string(),
        native_port: 0,
        mitm_host: "127.0.0.1".to_string(),
        mitm_port: 0,
        usage_poll_interval_secs: 300,
        model_map: HashMap::new(),
        client_token: None,
        native_audit: false,
        events_log: true,
        events_max_bytes: 10 * 1024 * 1024,
        stream_idle_timeout_secs: 300,
        pricing: HashMap::new(),
    }
}

fn two_accounts() -> Vec<Account> {
    vec![
        Account {
            id: "first".to_string(),
            label: "First".to_string(),
            api_key: "bad-key".to_string(),
            models: Vec::new(),
            source: KeySource::Literal,
        },
        Account {
            id: "second".to_string(),
            label: "Second".to_string(),
            api_key: "good-key".to_string(),
            models: Vec::new(),
            source: KeySource::Literal,
        },
    ]
}

fn account(id: &str, key: &str) -> Account {
    Account {
        id: id.to_string(),
        label: id.to_string(),
        api_key: key.to_string(),
        models: Vec::new(),
        source: KeySource::Literal,
    }
}

#[derive(Clone)]
struct Mock {
    seen: Arc<Mutex<Vec<String>>>,
}

async fn mock_handler(State(mock): State<Mock>, headers: HeaderMap) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    mock.seen.lock().unwrap().push(auth.clone());
    if auth == "Bearer good-key" {
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"ok":true}"#))
            .unwrap()
    } else {
        Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"error":{"code":"MODEL_NOT_IN_PLAN","message":"Model not in plan"}}"#,
            ))
            .unwrap()
    }
}

async fn spawn_mock() -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mock = Mock { seen: seen.clone() };
    let app = Router::new().fallback(mock_handler).with_state(mock);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen, handle)
}

#[derive(Clone, Debug)]
struct SeenRequest {
    path: String,
    query: Option<String>,
    auth: String,
    version: Option<String>,
    session_id: Option<String>,
    body: Value,
}

#[derive(Clone)]
struct FlexibleMock {
    seen: Arc<Mutex<Vec<SeenRequest>>>,
}

async fn flexible_handler(State(mock): State<FlexibleMock>, request: Request) -> Response {
    let path = request.uri().path().to_string();
    let query = request.uri().query().map(str::to_string);
    let headers = request.headers().clone();
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let version = headers
        .get("x-command-code-version")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let session_id = headers
        .get("commandcode-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body_bytes = to_bytes(request.into_body(), 1024 * 1024).await.unwrap_or_default();
    let body = serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
    mock.seen.lock().unwrap().push(SeenRequest {
        path: path.clone(),
        query,
        auth: auth.clone(),
        version,
        session_id,
        body: body.clone(),
    });

    if auth == "Bearer bad-key" {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"error":{"code":"MODEL_NOT_IN_PLAN","message":"Model not in plan"}}"#,
            ))
            .unwrap();
    }
    if path == "/provider/v1/models" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"data":[{"id":"model-one","name":"Model One","context_length":128000,"inputModalities":["text","image"]}]}"#,
            ))
            .unwrap();
    }
    if path == "/v1/usage/summary" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"fiveHour":{"used":1,"cap":10}}"#))
            .unwrap();
    }
    if path == "/provider/v1/embeddings" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"data":[{"embedding":[0.1,0.2],"index":0}],"usage":{"prompt_tokens":2}}"#,
            ))
            .unwrap();
    }
    if path == "/alpha/generate" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/x-ndjson")
            .body(Body::from(
                "{\"type\":\"finish\",\"usage\":{\"inputTokens\":3,\"outputTokens\":1}}\n",
            ))
            .unwrap();
    }
    if path == "/provider/v1/chat/completions" {
        if body.get("tools").is_some() {
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"id":"cmp","model":"model-one","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"q\":\"x\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}"#,
                ))
                .unwrap();
        }
        if body.get("stream").and_then(Value::as_bool) == Some(true) {
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hello \"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\n\
data: [DONE]\n\n";
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse))
                .unwrap();
        }
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"id":"cmp","model":"model-one","choices":[{"index":0,"message":{"role":"assistant","content":"hello","reasoning_content":"thinking"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#,
            ))
            .unwrap();
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"ok":true}"#))
        .unwrap()
}

async fn spawn_flexible_mock() -> (String, Arc<Mutex<Vec<SeenRequest>>>, tokio::task::JoinHandle<()>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mock = FlexibleMock { seen: seen.clone() };
    let app = Router::new().fallback(flexible_handler).with_state(mock);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen, handle)
}

async fn spawn_proxy(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn rotates_on_permission_failure_and_sticks_to_next_account() {
    let (upstream_url, seen, upstream_task) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("state.json");
    let config = test_config(upstream_url, two_accounts(), Features::default());
    let pool = Arc::new(Pool::new(state_path.clone()));
    let client = reqwest::Client::new();
    let proxy_app = app(AppState::new(config, pool, client.clone()));
    let (proxy_url, proxy_task) = spawn_proxy(proxy_app).await;

    let url = format!("{proxy_url}/v1/chat/completions");
    let body = json!({"model": "m", "messages": []});
    let response = client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.text().await.unwrap(), r#"{"ok":true}"#);
    assert_eq!(seen.lock().unwrap().clone(), vec!["Bearer bad-key", "Bearer good-key"]);

    seen.lock().unwrap().clear();
    let response = client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(seen.lock().unwrap().clone(), vec!["Bearer good-key"]);

    let state: Value = serde_json::from_str(&std::fs::read_to_string(state_path).unwrap()).unwrap();
    assert_eq!(state["integrations"]["commandcode"]["current"], "second");
    assert_eq!(
        state["integrations"]["commandcode"]["accounts"]["first"]["disabled"],
        false
    );
    assert_eq!(
        state["integrations"]["commandcode"]["accounts"]["first"]["blocked_models"]["m"],
        "model-not-in-plan"
    );
    assert_eq!(
        state["integrations"]["commandcode"]["accounts"]["second"]["disabled"],
        false
    );

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn records_usage_and_toggles_usage_endpoint() {
    let (upstream_url, _seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(
        upstream_url.clone(),
        vec![account("main", "key-one")],
        Features::default(),
    );
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool.clone(), client.clone()))).await;

    let response = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .json(&json!({"model": "model-one", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let report: Value = client
        .get(format!("{proxy_url}/usage"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["accounts"][0]["usage"]["requests"], 1);
    assert_eq!(report["accounts"][0]["usage"]["input_tokens"], 4);
    assert_eq!(report["accounts"][0]["usage"]["output_tokens"], 2);
    assert_eq!(report["totals"]["input_tokens"], 4);

    let disabled = Features {
        usage: false,
        openai: false,
        ..Default::default()
    };
    let disabled_config = test_config(upstream_url, vec![account("main", "key-one")], disabled);
    let (disabled_url, disabled_task) = spawn_proxy(app(AppState::new(disabled_config, pool, client.clone()))).await;
    assert_eq!(
        client
            .get(format!("{disabled_url}/usage"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .post(format!("{disabled_url}/v1/chat/completions"))
            .json(&json!({"model": "model-one", "messages": []}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    disabled_task.abort();
    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn translates_gemini_non_stream_and_stream() {
    let (upstream_url, seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let mut config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    config
        .model_map
        .insert("gemini-alias".to_string(), "model-one".to_string());
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool.clone(), client.clone()))).await;

    let response: Value = client
        .post(format!("{proxy_url}/v1beta/models/gemini-alias:generateContent"))
        .json(&json!({
            "systemInstruction": {"parts": [{"text": "be nice"}]},
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {"temperature": 0.2, "maxOutputTokens": 50}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let parts = response["candidates"][0]["content"]["parts"].as_array().unwrap();
    assert!(parts
        .iter()
        .any(|part| part["text"] == "hello" && part.get("thought").is_none()));
    assert!(parts
        .iter()
        .any(|part| part["thought"] == true && part["text"] == "thinking"));
    assert_eq!(response["usageMetadata"]["promptTokenCount"], 4);
    assert_eq!(response["usageMetadata"]["candidatesTokenCount"], 2);
    {
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.path, "/provider/v1/chat/completions");
        assert_eq!(last.auth, "Bearer key-one");
        assert_eq!(last.body["model"], "model-one");
        assert_eq!(last.body["messages"][0]["role"], "system");
        assert_eq!(last.body["messages"][1]["content"], "hi");
        assert_eq!(last.body["max_tokens"], 50);
        assert!(last.session_id.as_deref().unwrap().starts_with("fleet-"));
    }

    let text = client
        .post(format!(
            "{proxy_url}/v1beta/models/model-one:streamGenerateContent?alt=sse"
        ))
        .json(&json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("\"text\":\"hello \""));
    assert!(text.contains("\"text\":\"world\""));
    assert!(text.contains("\"finishReason\":\"STOP\""));
    assert!(text.contains("\"promptTokenCount\":4"));

    let array: Value = client
        .post(format!("{proxy_url}/v1beta/models/model-one:streamGenerateContent"))
        .json(&json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let elements = array.as_array().expect("json array");
    assert!(!elements.is_empty());
    assert!(elements
        .iter()
        .any(|chunk| chunk.to_string().contains("\"text\":\"hello \"")));
    assert!(elements
        .iter()
        .any(|chunk| chunk["candidates"][0]["finishReason"] == "STOP"));

    let tools_response: Value = client
        .post(format!("{proxy_url}/v1beta/models/model-one:generateContent"))
        .json(&json!({
            "contents": [{"role": "user", "parts": [{"text": "lookup"}]}],
            "tools": [{"functionDeclarations": [{"name": "lookup", "description": "find", "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}}]}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let function_call = &tools_response["candidates"][0]["content"]["parts"][0]["functionCall"];
    assert_eq!(function_call["name"], "lookup");
    assert_eq!(function_call["args"]["q"], "x");
    assert_eq!(
        seen.lock().unwrap().last().unwrap().body["tools"][0]["function"]["name"],
        "lookup"
    );

    let _ = client
        .post(format!("{proxy_url}/v1beta/models/model-one:generateContent"))
        .json(&json!({
            "contents": [{"role": "user", "parts": [{"text": "see"}, {"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo"}}]}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let image_request = seen.lock().unwrap().last().unwrap().body.clone();
    let content = image_request["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content[1]["type"], "image_url");
    assert!(content[1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,iVBORw0KGgo"));

    let models: Value = client
        .get(format!("{proxy_url}/v1beta/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["models"][0]["name"], "models/model-one");

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn translates_ollama_chat_tags_and_stream() {
    let (upstream_url, _seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool.clone(), client.clone()))).await;

    let response: Value = client
        .post(format!("{proxy_url}/api/chat"))
        .json(&json!({
            "model": "model-one",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["message"]["content"], "hello");
    assert_eq!(response["done"], true);
    assert_eq!(response["prompt_eval_count"], 4);
    assert_eq!(response["eval_count"], 2);

    let text = client
        .post(format!("{proxy_url}/api/chat"))
        .json(&json!({
            "model": "model-one",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("\"content\":\"hello \""));
    assert!(text.contains("\"content\":\"world\""));
    assert!(text.contains("\"done\":true"));

    let tags: Value = client
        .get(format!("{proxy_url}/api/tags"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tags["models"][0]["name"], "model-one");
    assert_eq!(tags["models"][0]["details"]["display_name"], "Model One");
    assert_eq!(tags["models"][0]["details"]["vision"], true);

    let show: Value = client
        .post(format!("{proxy_url}/api/show"))
        .json(&json!({"model": "model-one"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(show["details"]["display_name"], "Model One");
    assert_eq!(show["capabilities"][2], "vision");

    let tools_response: Value = client
        .post(format!("{proxy_url}/api/chat"))
        .json(&json!({
            "model": "model-one",
            "messages": [{"role": "user", "content": "lookup"}],
            "tools": [{"type": "function", "function": {"name": "lookup", "parameters": {"type": "object", "properties": {}}}}],
            "stream": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tools_response["message"]["tool_calls"][0]["function"]["name"], "lookup");
    assert_eq!(
        tools_response["message"]["tool_calls"][0]["function"]["arguments"]["q"],
        "x"
    );

    let _ = client
        .post(format!("{proxy_url}/api/chat"))
        .json(&json!({
            "model": "model-one",
            "messages": [{"role": "user", "content": "img", "images": ["/9j/AAAA"]}],
            "stream": false
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let image_request = _seen.lock().unwrap().last().unwrap().body.clone();
    assert!(image_request["messages"][0]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/jpeg;base64,/9j/AAAA"));

    let embed: Value = client
        .post(format!("{proxy_url}/api/embed"))
        .json(&json!({"model": "model-one", "input": "hi"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(embed["embeddings"][0][0], 0.1);
    let legacy: Value = client
        .post(format!("{proxy_url}/api/embeddings"))
        .json(&json!({"model": "model-one", "prompt": "hi"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(legacy["embedding"][1], 0.2);

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn gemini_and_ollama_fail_over_on_bad_account() {
    let (upstream_url, _seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(
        upstream_url,
        vec![account("first", "bad-key"), account("second", "key-one")],
        Features::default(),
    );
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool, client.clone()))).await;

    let gemini: Value = client
        .post(format!("{proxy_url}/v1beta/models/model-one:generateContent"))
        .json(&json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let parts = gemini["candidates"][0]["content"]["parts"].as_array().unwrap();
    assert!(parts
        .iter()
        .any(|part| part["text"] == "hello" && part.get("thought").is_none()));

    let ollama: Value = client
        .post(format!("{proxy_url}/api/chat"))
        .json(&json!({"model": "model-one", "messages": [{"role": "user", "content": "hi"}], "stream": false}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ollama["message"]["content"], "hello");

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn native_proxy_swaps_generation_credentials_and_preserves_auth_routes() {
    let (upstream_url, seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    let (native_url, native_task) = spawn_proxy(native::app(AppState::new(config, pool.clone(), client.clone()))).await;

    let response = client
        .post(format!("{native_url}/alpha/generate?trace=1"))
        .header(header::AUTHORIZATION, "Bearer dummy")
        .header("x-command-code-version", "1.2.3")
        .header("x-session-id", "native-42")
        .json(&json!({"model": "model-one", "params": {"stream": true}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    {
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.path, "/alpha/generate");
        assert_eq!(last.query.as_deref(), Some("trace=1"));
        assert_eq!(last.auth, "Bearer key-one");
        assert_eq!(last.version.as_deref(), Some("1.2.3"));
        assert_eq!(last.session_id.as_deref(), Some("native-42"));
    }

    let response = client
        .post(format!("{native_url}/auth/login"))
        .header(header::AUTHORIZATION, "Bearer original-login-token")
        .json(&json!({"step": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    {
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.path, "/auth/login");
        assert_eq!(last.auth, "Bearer original-login-token");
    }

    let health: Value = client
        .get(format!("{native_url}/__proxy/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["mode"], "native");
    let report = pool.usage_report(&[("main".to_string(), "main".to_string())]);
    assert_eq!(report.totals.requests, 1);
    assert_eq!(report.totals.input_tokens, 3);
    assert_eq!(report.totals.output_tokens, 1);

    native_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn native_metadata_pins_current_account_and_generation_fails_over() {
    let (upstream_url, seen, upstream_task) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(upstream_url, two_accounts(), Features::default());
    let (native_url, native_task) = spawn_proxy(native::app(AppState::new(config, pool, client.clone()))).await;

    let response = client
        .get(format!("{native_url}/v1/usage/summary"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(seen.lock().unwrap().clone(), vec!["Bearer bad-key"]);

    seen.lock().unwrap().clear();
    let response = client
        .post(format!("{native_url}/alpha/generate"))
        .json(&json!({"model": "m", "params": {"stream": true}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(seen.lock().unwrap().clone(), vec!["Bearer bad-key", "Bearer good-key"]);

    native_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn client_token_auth_protects_endpoints_but_not_health_or_dashboard() {
    let (upstream_url, _seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let mut config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    config.client_token = Some("secret-token".to_string());
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool, client.clone()))).await;

    assert_eq!(
        client
            .get(format!("{proxy_url}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    let dashboard = client.get(format!("{proxy_url}/")).send().await.unwrap();
    assert_eq!(dashboard.status(), reqwest::StatusCode::OK);
    assert!(dashboard.text().await.unwrap().contains("commandcode-fleet"));
    assert_eq!(
        client
            .post(format!("{proxy_url}/v1/chat/completions"))
            .json(&json!({"model": "model-one", "messages": []}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("{proxy_url}/v1/chat/completions"))
            .header("x-proxy-token", "secret-token")
            .json(&json!({"model": "model-one", "messages": []}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    assert_eq!(
        client
            .get(format!("{proxy_url}/usage?token=secret-token"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn usage_poller_records_upstream_summary() {
    let (upstream_url, _seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Pool::new(dir.path().join("state.json"));
    let client = reqwest::Client::new();
    let config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    usage::poll_usage_once(&config, &pool, &client).await;
    let report = pool.usage_report(&[("main".to_string(), "main".to_string())]);
    let summary = report.accounts[0].upstream_summary.as_ref().expect("summary");
    assert_eq!(summary.summary["fiveHour"]["used"], 1);
    assert_eq!(_seen.lock().unwrap().last().unwrap().version.as_deref(), Some("1.74.0"));
    upstream_task.abort();
}

#[tokio::test]
async fn admin_api_session_affinity_metrics_and_event_stats() {
    let (upstream_url, seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("state.json");
    let pool = Arc::new(Pool::new(state_path));
    let client = reqwest::Client::new();
    let config = test_config(
        upstream_url,
        vec![account("a", "key-one"), account("b", "key-two")],
        Features::default(),
    );
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool, client.clone()))).await;

    let response = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header("x-session-id", "session-1")
        .json(&json!({"model": "model-one", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let disable: Value = client
        .post(format!("{proxy_url}/api/accounts/a/disable"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(disable["accounts"][0]["disabled"], true);
    let enable: Value = client
        .post(format!("{proxy_url}/api/accounts/a/enable"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(enable["accounts"][0]["disabled"], false);
    let used: Value = client
        .post(format!("{proxy_url}/api/accounts/b/use"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(used["current"], "b");

    let response = client
        .post(format!("{proxy_url}/api/accounts/b/use"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let _ = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header("x-session-id", "session-1")
        .json(&json!({"model": "model-one", "messages": []}))
        .send()
        .await
        .unwrap();
    let _ = client
        .post(format!("{proxy_url}/api/accounts/b/use"))
        .send()
        .await
        .unwrap();
    let _ = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .json(&json!({"model": "model-one", "messages": []}))
        .send()
        .await
        .unwrap();
    let auths: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.auth.clone())
        .collect();
    assert_eq!(auths, vec!["Bearer key-one", "Bearer key-one", "Bearer key-two"]);

    let accounts: Value = client
        .get(format!("{proxy_url}/api/accounts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accounts["usage"]["totals"]["requests"], 3);
    let metrics = client
        .get(format!("{proxy_url}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics.contains("commandcode_fleet_requests_total"));
    assert!(metrics.contains("commandcode_fleet_tokens_total"));

    let summary =
        commandcode_fleet_proxy::stats::summarize_events_file(&dir.path().join("events.jsonl")).expect("stats");
    assert!(summary["events"].as_u64().unwrap() >= 3);
    assert_eq!(summary["accounts"]["a"]["requests"], 2);
    assert_eq!(summary["accounts"]["b"]["requests"], 1);

    let reset: Value = client
        .post(format!("{proxy_url}/api/accounts/reset"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset["ok"], true);

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn decompresses_gzip_requests_and_rejects_websocket_upgrade() {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    let (upstream_url, seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool, client.clone()))).await;

    let payload = json!({"model": "model-one", "messages": [{"role": "user", "content": "hi"}]});
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&serde_json::to_vec(&payload).unwrap()).unwrap();
    let compressed = encoder.finish().unwrap();
    let response = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header(header::CONTENT_ENCODING, "gzip")
        .header(header::CONTENT_TYPE, "application/json")
        .body(compressed)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(seen.lock().unwrap().last().unwrap().body["model"], "model-one");

    let response = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header(header::UPGRADE, "websocket")
        .json(&json!({"model": "model-one", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UPGRADE_REQUIRED);

    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn forwards_or_synthesizes_commandcode_session_id_upstream() {
    let (upstream_url, seen, upstream_task) = spawn_flexible_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = Arc::new(Pool::new(dir.path().join("state.json")));
    let client = reqwest::Client::new();
    let config = test_config(upstream_url, vec![account("main", "key-one")], Features::default());
    let (proxy_url, proxy_task) = spawn_proxy(app(AppState::new(config, pool, client.clone()))).await;

    // 1. Explicit CommandCode-Session-Id is preserved verbatim.
    let response = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header("CommandCode-Session-Id", "explicit-cc-session")
        .json(&json!({"model": "model-one", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        seen.lock().unwrap().last().unwrap().session_id.as_deref(),
        Some("explicit-cc-session")
    );

    // 2. Agent session headers (e.g. x-claude-code-session-id) are normalized to CommandCode-Session-Id.
    let response = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("X-Claude-Code-Session-Id", "claude-session-42")
        .json(&json!({"model": "model-one", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        seen.lock().unwrap().last().unwrap().session_id.as_deref(),
        Some("claude-session-42")
    );

    // 3. Requests without any session header get a synthesized fleet-... CommandCode-Session-Id.
    let response = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .json(&json!({"model": "model-one", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let fallback = seen
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .session_id
        .clone()
        .expect("fallback CommandCode-Session-Id must be sent");
    assert!(
        fallback.starts_with("fleet-"),
        "expected fleet-... fallback, got {fallback}"
    );

    proxy_task.abort();
    upstream_task.abort();
}
