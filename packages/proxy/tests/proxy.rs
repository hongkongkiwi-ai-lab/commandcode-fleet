use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::Router;
use multi_commandcode_proxy::config::{Account, Config};
use multi_commandcode_proxy::pool::Pool;
use multi_commandcode_proxy::server::{app, AppState};
use serde_json::json;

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

#[tokio::test]
async fn rotates_on_permission_failure_and_sticks_to_next_account() {
    let (upstream_url, seen, upstream_task) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("state.json");
    let config = Config {
        base_url: upstream_url,
        host: "127.0.0.1".to_string(),
        port: 0,
        http1: false,
        accounts: vec![
            Account {
                id: "first".to_string(),
                label: "First".to_string(),
                api_key: "bad-key".to_string(),
            },
            Account {
                id: "second".to_string(),
                label: "Second".to_string(),
                api_key: "good-key".to_string(),
            },
        ],
    };
    let pool = Arc::new(Pool::new(state_path.clone()));
    let client = reqwest::Client::new();
    let proxy_app = app(AppState::new(config, pool, client.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy_task = tokio::spawn(async move {
        let _ = axum::serve(listener, proxy_app).await;
    });

    let url = format!("http://{addr}/v1/chat/completions");
    let body = json!({"model": "m", "messages": []});
    let response = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.text().await.unwrap(),
        r#"{"ok":true}"#
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec!["Bearer bad-key", "Bearer good-key"]
    );

    // Second request sticks to the healthy account without touching the disabled one.
    seen.lock().unwrap().clear();
    let response = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(seen.lock().unwrap().clone(), vec!["Bearer good-key"]);

    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(state_path).unwrap()).unwrap();
    assert_eq!(state["integrations"]["commandcode"]["current"], "second");
    assert_eq!(
        state["integrations"]["commandcode"]["accounts"]["first"]["disabled"],
        true
    );
    assert_eq!(
        state["integrations"]["commandcode"]["accounts"]["second"]["disabled"],
        false
    );

    proxy_task.abort();
    upstream_task.abort();
}
