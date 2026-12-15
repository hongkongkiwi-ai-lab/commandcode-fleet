use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use multi_commandcode_proxy::config::{default_state_path, Config};
use multi_commandcode_proxy::pool::Pool;
use multi_commandcode_proxy::server::{app, AppState};

fn print_help() {
    println!(
        "multi-commandcode-proxy {}\n\n\
Local OpenAI/Anthropic-compatible proxy for multiple Command Code accounts with sticky failover.\n\n\
Usage: multi-commandcode-proxy [options]\n\n\
Options:\n  --config <path>   Config JSON (default ~/.config/multi-commandcode-provider/proxy.json)\n  --state <path>    State JSON (default ~/.cache/multi-commandcode-provider/proxy/state.json)\n  -h, --help        Show this help\n  -V, --version     Show version\n\n\
Environment:\n  COMMANDCODE_API_KEYS          Comma-separated keys when no config file is used\n  COMMANDCODE_API_KEY           Single key fallback\n  MULTI_COMMANDCODE_PROXY_HOST  Bind host (default 127.0.0.1)\n  MULTI_COMMANDCODE_PROXY_PORT  Bind port (default 8787)\n  MULTI_COMMANDCODE_STATE_DIR   Override cache state root\n  XDG_CACHE_HOME / XDG_CONFIG_HOME",
        env!("CARGO_PKG_VERSION")
    );
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("multi-commandcode-proxy: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let mut config_path: Option<PathBuf> = None;
    let mut state_path: Option<PathBuf> = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                config_path = args.next().map(PathBuf::from);
                if config_path.is_none() {
                    return Err("--config requires a path".to_string());
                }
            }
            "--state" => {
                state_path = args.next().map(PathBuf::from);
                if state_path.is_none() {
                    return Err("--state requires a path".to_string());
                }
            }
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "-V" | "--version" => {
                println!("multi-commandcode-proxy {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other} (try --help)")),
        }
    }

    let config = Config::load(config_path.as_deref())?;
    let address = format!("{}:{}", config.host, config.port);
    let http1 = config.http1;
    let state_path = state_path.unwrap_or_else(default_state_path);
    let pool = Arc::new(Pool::new(state_path));
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if http1 {
        builder = builder.http1_only();
    }
    let client = builder
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let listener = tokio::net::TcpListener::bind(&address)
        .await
        .map_err(|error| format!("failed to bind {address}: {error}"))?;
    println!("multi-commandcode-proxy listening on http://{address}");

    let state = AppState::new(config, pool, client);
    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| format!("server error: {error}"))
}
