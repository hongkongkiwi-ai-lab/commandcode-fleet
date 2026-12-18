use std::env;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use commandcode_fleet_proxy::config::{default_config_path, default_state_path, Config};
use commandcode_fleet_proxy::pool::Pool;
use commandcode_fleet_proxy::server::{app, AppState};
use commandcode_fleet_proxy::{native, stats, usage};
use serde_json::{json, Value};

fn print_help() {
    println!(
        "commandcode-fleet {}\n\n\
Local multi-account Command Code provider + proxy.\n\n\
Usage:\n  commandcode-fleet [options]\n  commandcode-fleet warp [options] -- <command> [args...]\n  commandcode-fleet status|accounts|usage|metrics|doctor [options]\n  commandcode-fleet use|enable|disable|reset <account-id> [options]\n  commandcode-fleet stats [--file <events.jsonl>] [--json]\n  commandcode-fleet init [config-path] [--force]\n  commandcode-fleet setup <opencode|dsh|command-code|claude|codex|gemini|ollama> [--config <path>]\n\n\
Server options:\n  --config <path>        Config JSON (default ~/.config/commandcode-fleet/proxy.json)\n  --state <path>         State JSON (default ~/.cache/commandcode-fleet/proxy/state.json)\n  --host <host>          Override protocol listen host\n  --port <port>          Override protocol listen port (default 8787)\n  --native-host <host>   Override native passthrough listen host (default protocol host)\n  --native-port <port>   Native passthrough port (default 8788; 0 disables)\n  --enable <features>    Enable comma-separated features (applies after config/env)\n  --disable <features>   Disable comma-separated features\n  -h, --help             Show this help\n  -V, --version          Show version\n\n\
Warp options:\n  --config <path>        Config JSON used to resolve listen ports\n  --protocol-url <url>   Override protocol URL passed to the child client\n  --native-url <url>     Override native URL passed to the child client\n  --auto-start           Start the proxy daemon when it is not reachable\n  -- <command> [args...] Run a client with proxy environment variables\n\n\
Management options:\n  --config <path>        Config JSON used to resolve the local proxy URL\n  --url <url>            Proxy protocol URL (default from config or http://127.0.0.1:8787)\n  --token <token>        Client token (default from config/env)\n  --live                 For doctor: verify upstream auth, models, and usage summary\n\n\
Features:\n  anthropic  POST /v1/messages, /v1/messages/count_tokens\n  openai     POST /v1/chat/completions, /v1/responses, /v1/embeddings, GET /v1/models\n  gemini     POST /v1beta/models/{{model}}:generateContent / :streamGenerateContent, GET /v1beta/models\n  ollama     POST /api/chat, /api/generate, /api/embed, /api/embeddings, /api/show, GET /api/tags\n  native     Transparent Command Code passthrough listener\n  usage      Per-account usage ledger + GET /usage\n  usage_poll Background /v1/usage/summary polling\n  all        Every feature\n\n\
Environment:\n  COMMANDCODE_API_KEYS / COMMANDCODE_API_KEY   Keys when no config file is used\n  COMMANDCODE_FLEET_PROXY_HOST / _PORT          Protocol listener\n  COMMANDCODE_FLEET_NATIVE_HOST / _PORT         Native listener\n  COMMANDCODE_FLEET_FEATURES                    Comma-separated enabled feature set\n  COMMANDCODE_FLEET_CLIENT_TOKEN                Require this token on proxy endpoints\n  COMMANDCODE_FLEET_NATIVE_AUDIT                Log native route policies (1/true)\n  COMMANDCODE_FLEET_EVENTS_LOG                  Append usage events (default true)\n  COMMANDCODE_FLEET_STATE_DIR                   Override cache state root\n  COMMANDCODE_FLEET_USAGE_POLL_INTERVAL_SECS    Usage poll interval (default 300)\n  XDG_CACHE_HOME / XDG_CONFIG_HOME",
        env!("CARGO_PKG_VERSION")
    );
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("commandcode-fleet: {error}");
        std::process::exit(1);
    }
}

fn local_url(host: &str, port: u16) -> String {
    let host = match host {
        "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        other => other,
    };
    format!("http://{host}:{port}")
}

fn tcp_reachable(url: &str) -> bool {
    let without_scheme = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let host_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    let host_port = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let Ok(mut addresses) = host_port.to_socket_addrs() else {
        return false;
    };
    let Some(address) = addresses.next() else {
        return false;
    };
    TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

fn warp(args: &[String]) -> Result<i32, String> {
    let mut config_path: Option<PathBuf> = None;
    let mut protocol_url: Option<String> = None;
    let mut native_url: Option<String> = None;
    let mut auto_start = false;
    let mut command_index: Option<usize> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--config" => {
                index += 1;
                let value = args.get(index).ok_or("--config requires a path")?;
                config_path = Some(PathBuf::from(value));
            }
            "--protocol-url" | "--protocol" => {
                index += 1;
                protocol_url = Some(args.get(index).ok_or("--protocol-url requires a value")?.clone());
            }
            "--native-url" | "--native" => {
                index += 1;
                native_url = Some(args.get(index).ok_or("--native-url requires a value")?.clone());
            }
            "--auto-start" | "--start" => {
                auto_start = true;
            }
            "-h" | "--help" => {
                print_help();
                return Ok(0);
            }
            "--" => {
                command_index = Some(index + 1);
                break;
            }
            other if !other.starts_with('-') => {
                command_index = Some(index);
                break;
            }
            other => return Err(format!("unknown warp argument: {other} (try --help)")),
        }
        index += 1;
    }
    let Some(command_index) = command_index else {
        return Err("warp requires a command after --".to_string());
    };
    let command_args = &args[command_index..];
    let Some(program) = command_args.first() else {
        return Err("warp requires a command after --".to_string());
    };

    let config = Config::load(config_path.as_deref()).ok();
    let protocol_url = protocol_url.unwrap_or_else(|| match config.as_ref() {
        Some(config) => local_url(&config.host, config.port),
        None => "http://127.0.0.1:8787".to_string(),
    });
    let protocol_url = protocol_url.trim_end_matches('/').to_string();
    let native_url = native_url.unwrap_or_else(|| match config.as_ref() {
        Some(config) => local_url(&config.native_host, config.native_port),
        None => "http://127.0.0.1:8788".to_string(),
    });
    let native_url = native_url.trim_end_matches('/').to_string();
    let token = config
        .as_ref()
        .and_then(|config| config.client_token.clone())
        .or_else(|| {
            env::var("COMMANDCODE_FLEET_CLIENT_TOKEN")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        });
    let client_key = token.clone().unwrap_or_else(|| "dummy".to_string());

    let mut daemon: Option<std::process::Child> = None;
    if auto_start && !tcp_reachable(&protocol_url) {
        let executable = env::current_exe().map_err(|error| format!("failed to locate executable: {error}"))?;
        let mut daemon_command = Command::new(executable);
        if let Some(path) = config_path.as_ref() {
            daemon_command.arg("--config").arg(path);
        }
        daemon_command.stdout(Stdio::null()).stderr(Stdio::inherit());
        let child = daemon_command
            .spawn()
            .map_err(|error| format!("failed to start proxy daemon: {error}"))?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && !tcp_reachable(&protocol_url) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if !tcp_reachable(&protocol_url) {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("proxy did not become reachable at {protocol_url}"));
        }
        eprintln!("[warp] started proxy daemon at {protocol_url}");
        daemon = Some(child);
    }

    let mut command = Command::new(program);
    command.args(&command_args[1..]);
    command.env("ANTHROPIC_BASE_URL", &protocol_url);
    command.env("OPENAI_BASE_URL", format!("{protocol_url}/v1"));
    command.env("OLLAMA_HOST", &protocol_url);
    command.env("GOOGLE_GEMINI_BASE_URL", &protocol_url);
    command.env("GOOGLE_GENAI_BASE_URL", &protocol_url);
    command.env("GEMINI_API_BASE_URL", &protocol_url);
    command.env("COMMANDCODE_SANDBOX", "true");
    command.env("COMMANDCODE_API_URL", &native_url);

    if token.is_some() {
        command.env("ANTHROPIC_API_KEY", &client_key);
        command.env("ANTHROPIC_AUTH_TOKEN", &client_key);
        command.env("OPENAI_API_KEY", &client_key);
        command.env("GEMINI_API_KEY", &client_key);
        command.env("COMMANDCODE_API_KEY", &client_key);
    } else {
        if env::var_os("ANTHROPIC_API_KEY").is_none() && env::var_os("ANTHROPIC_AUTH_TOKEN").is_none() {
            command.env("ANTHROPIC_API_KEY", &client_key);
        }
        if env::var_os("OPENAI_API_KEY").is_none() {
            command.env("OPENAI_API_KEY", &client_key);
        }
        if env::var_os("GEMINI_API_KEY").is_none() {
            command.env("GEMINI_API_KEY", &client_key);
        }
        if env::var_os("COMMANDCODE_API_KEY").is_none() {
            command.env("COMMANDCODE_API_KEY", &client_key);
        }
    }

    eprintln!(
        "[warp] {program} -> protocol {protocol_url}, native {native_url}{}",
        if token.is_some() { " (client token)" } else { "" }
    );
    let status = command
        .status()
        .map_err(|error| format!("failed to launch {program}: {error}"));
    if let Some(mut child) = daemon {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(status?.code().unwrap_or(1))
}

#[derive(Default)]
struct ManagementArgs {
    config_path: Option<PathBuf>,
    url: Option<String>,
    token: Option<String>,
    file: Option<PathBuf>,
    json: bool,
    force: bool,
    live: bool,
    positional: Vec<String>,
}

fn parse_management_args(args: &[String]) -> Result<ManagementArgs, String> {
    let mut parsed = ManagementArgs::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--config" => {
                index += 1;
                parsed.config_path = Some(PathBuf::from(args.get(index).ok_or("--config requires a path")?));
            }
            "--url" => {
                index += 1;
                parsed.url = Some(args.get(index).ok_or("--url requires a value")?.clone());
            }
            "--token" => {
                index += 1;
                parsed.token = Some(args.get(index).ok_or("--token requires a value")?.clone());
            }
            "--file" => {
                index += 1;
                parsed.file = Some(PathBuf::from(args.get(index).ok_or("--file requires a path")?));
            }
            "--json" => parsed.json = true,
            "--force" => parsed.force = true,
            "--live" => parsed.live = true,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other if other.starts_with('-') => return Err(format!("unknown option: {other} (try --help)")),
            other => parsed.positional.push(other.to_string()),
        }
        index += 1;
    }
    Ok(parsed)
}

struct RemoteTarget {
    base_url: String,
    token: Option<String>,
}

fn resolve_remote(args: &ManagementArgs) -> RemoteTarget {
    let config = Config::load(args.config_path.as_deref()).ok();
    let base_url = args
        .url
        .clone()
        .unwrap_or_else(|| match config.as_ref() {
            Some(config) => local_url(&config.host, config.port),
            None => "http://127.0.0.1:8787".to_string(),
        })
        .trim_end_matches('/')
        .to_string();
    let token = args
        .token
        .clone()
        .or_else(|| config.as_ref().and_then(|config| config.client_token.clone()))
        .or_else(|| {
            env::var("COMMANDCODE_FLEET_CLIENT_TOKEN")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        });
    RemoteTarget { base_url, token }
}

async fn remote_request(
    target: &RemoteTarget,
    method: reqwest::Method,
    path: &str,
    pretty_json: bool,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let mut request = client.request(method, format!("{}{path}", target.base_url));
    if let Some(token) = target.token.as_deref() {
        request = request.header("x-proxy-token", token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("request to {} failed: {error}", target.base_url))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if pretty_json {
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| text.clone())
            );
        } else {
            println!("{text}");
        }
    } else {
        print!("{text}");
        if !text.ends_with('\n') {
            println!();
        }
    }
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("request failed with HTTP {}", status.as_u16()))
    }
}

async fn management_command(command: &str, args: &[String]) -> Result<(), String> {
    let parsed = parse_management_args(args)?;
    match command {
        "status" => {
            let target = resolve_remote(&parsed);
            remote_request(&target, reqwest::Method::GET, "/api/status", true).await
        }
        "accounts" => {
            let target = resolve_remote(&parsed);
            remote_request(&target, reqwest::Method::GET, "/api/accounts", true).await
        }
        "usage" => {
            let target = resolve_remote(&parsed);
            remote_request(&target, reqwest::Method::GET, "/api/usage", true).await
        }
        "metrics" => {
            let target = resolve_remote(&parsed);
            remote_request(&target, reqwest::Method::GET, "/metrics", false).await
        }
        "use" | "enable" | "disable" => {
            let id = parsed
                .positional
                .first()
                .ok_or_else(|| format!("{command} requires an account id"))?;
            let target = resolve_remote(&parsed);
            let path = format!("/api/accounts/{}/{}", id.replace('/', "%2F"), command);
            remote_request(&target, reqwest::Method::POST, &path, true).await
        }
        "reset" => {
            let target = resolve_remote(&parsed);
            let path = match parsed.positional.first() {
                Some(id) => format!("/api/accounts/{}/reset", id.replace('/', "%2F")),
                None => "/api/accounts/reset".to_string(),
            };
            remote_request(&target, reqwest::Method::POST, &path, true).await
        }
        "stats" => stats_command(&parsed),
        "init" => init_command(&parsed),
        "setup" => setup_command(&parsed),
        "doctor" => doctor_command(&parsed).await,
        other => Err(format!("unknown command: {other} (try --help)")),
    }
}

fn stats_command(args: &ManagementArgs) -> Result<(), String> {
    let path = args
        .file
        .clone()
        .unwrap_or_else(|| default_state_path().with_file_name("events.jsonl"));
    let pricing = Config::load(args.config_path.as_deref())
        .map(|config| config.pricing)
        .unwrap_or_default();
    let summary = stats::summarize_events_file_with_pricing(&path, &pricing)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_else(|_| summary.to_string())
        );
        return Ok(());
    }
    if let Some(file) = summary.get("file").and_then(Value::as_str) {
        println!("events file: {file}");
    }
    println!(
        "events: {} (invalid lines: {})",
        summary["events"], summary["invalid_lines"]
    );
    let totals = &summary["totals"];
    println!(
        "totals: requests={} input={} output={} cache_read={} reasoning={} est_cost_usd={}",
        totals["requests"],
        totals["input_tokens"],
        totals["output_tokens"],
        totals["cache_read_tokens"],
        totals["reasoning_tokens"],
        totals["estimated_cost_usd"]
    );
    for (title, section) in [("accounts", "accounts"), ("models", "models"), ("modes", "modes")] {
        println!("{title}:");
        if let Some(map) = summary.get(section).and_then(Value::as_object) {
            for (key, bucket) in map {
                println!(
                    "  {key}: requests={} input={} output={} cache_read={} reasoning={} est_cost_usd={}",
                    bucket["requests"],
                    bucket["input_tokens"],
                    bucket["output_tokens"],
                    bucket["cache_read_tokens"],
                    bucket["reasoning_tokens"],
                    bucket["estimated_cost_usd"]
                );
            }
        }
    }
    Ok(())
}

fn setup_command(args: &ManagementArgs) -> Result<(), String> {
    let target = args
        .positional
        .first()
        .ok_or("setup requires a target: opencode|dsh|command-code|claude|codex|gemini|ollama")?
        .to_ascii_lowercase();
    let config = Config::load(args.config_path.as_deref()).ok();
    let host = config.as_ref().map(|c| c.host.as_str()).unwrap_or("127.0.0.1");
    let port = config.as_ref().map(|c| c.port).unwrap_or(8787);
    let native_host = config.as_ref().map(|c| c.native_host.as_str()).unwrap_or(host);
    let native_port = config.as_ref().map(|c| c.native_port).unwrap_or(8788);
    let protocol = local_url(host, port);
    let native = local_url(native_host, native_port);
    let token = config.as_ref().and_then(|c| c.client_token.clone()).or_else(|| {
        env::var("COMMANDCODE_FLEET_CLIENT_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    let key = token.clone().unwrap_or_else(|| "dummy".to_string());
    match target.as_str() {
        "opencode" => {
            let mut options = serde_json::Map::new();
            options.insert("providers".to_string(), json!(["commandcode"]));
            options.insert("proxyUrl".to_string(), json!(native));
            options.insert("protocolUrl".to_string(), json!(protocol));
            if let Some(token) = token.as_ref() {
                options.insert("proxyToken".to_string(), json!(token));
            }
            let snippet = json!({
                "plugins": [
                    { "package": "commandcode-fleet-opencode", "options": options }
                ]
            });
            println!("OpenCode setup:");
            println!("1. opencode plugin add commandcode-fleet-opencode");
            println!("2. Merge into ~/.config/opencode/opencode.json:");
            println!("{}", serde_json::to_string_pretty(&snippet).unwrap_or_default());
            println!(
                "3. Keep a dummy `commandcode` credential present (`opencode auth login commandcode`), then restart OpenCode."
            );
            println!("   Or point a custom OpenAI-compatible provider at {protocol}/v1 with key dummy.");
        }
        "dsh" => {
            println!("DSH setup:");
            println!("1. dsh plugin --profile web add commandcode-fleet-dsh");
            println!("2. Add to the profile cordis.patch.yml:");
            println!(
                "- id: commandcode-go-provider\n  name: commandcode-fleet-dsh\n  config:\n    proxyUrl: {native}\n    baseURL: https://api.commandcode.ai"
            );
        }
        "command-code" => {
            println!("export COMMANDCODE_SANDBOX=true");
            println!("export COMMANDCODE_API_URL={native}");
            println!("export COMMANDCODE_API_KEY={key}");
        }
        "claude" => {
            println!("export ANTHROPIC_BASE_URL={protocol}");
            println!("export ANTHROPIC_API_KEY={key}");
            println!("# or: commandcode-fleet warp -- claude");
        }
        "codex" => {
            println!("export OPENAI_BASE_URL={protocol}/v1");
            println!("export OPENAI_API_KEY={key}");
            println!("# or: commandcode-fleet warp -- codex");
        }
        "gemini" => {
            println!("export GOOGLE_GEMINI_BASE_URL={protocol}");
            println!("export GOOGLE_GENAI_BASE_URL={protocol}");
            println!("export GEMINI_API_BASE_URL={protocol}");
            println!("export GEMINI_API_KEY={key}");
        }
        "ollama" => {
            println!("export OLLAMA_HOST={protocol}");
            println!("# or: commandcode-fleet warp -- ollama run <model>");
        }
        other => return Err(format!("unknown setup target: {other}")),
    }
    Ok(())
}

fn init_command(args: &ManagementArgs) -> Result<(), String> {
    let path = args
        .config_path
        .clone()
        .or_else(|| args.positional.first().map(PathBuf::from))
        .unwrap_or_else(default_config_path);
    if path.exists() && !args.force {
        return Err(format!("{} already exists; pass --force to overwrite", path.display()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    let template = json!({
        "base_url": "https://api.commandcode.ai",
        "host": "127.0.0.1",
        "port": 8787,
        "native_host": "127.0.0.1",
        "native_port": 8788,
        "http1": false,
        "features": {
            "anthropic": true,
            "openai": true,
            "gemini": true,
            "ollama": true,
            "native": true,
            "usage": true,
            "usage_poll": false
        },
        "usage_poll_interval_secs": 300,
        "native_audit": false,
        "events_log": true,
        "stream_idle_timeout_secs": 300,
        "pricing": {},
        "accounts": [
            { "id": "main", "label": "Command Code 1", "apiKeyEnv": "COMMANDCODE_API_KEY" },
            { "id": "backup", "label": "Command Code 2", "apiKeyEnv": "COMMANDCODE_API_KEY_2" }
        ]
    });
    let serialized = serde_json::to_string_pretty(&template).map_err(|error| error.to_string())?;
    std::fs::write(&path, format!("{serialized}\n"))
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    println!("wrote {}", path.display());
    println!(
        "next: export COMMANDCODE_API_KEY and COMMANDCODE_API_KEY_2, then run `commandcode-fleet --config {}`",
        path.display()
    );
    Ok(())
}

async fn doctor_command(args: &ManagementArgs) -> Result<(), String> {
    let config_result = Config::load(args.config_path.as_deref());
    match &config_result {
        Ok(config) => {
            println!("config: ok");
            println!("base_url: {}", config.base_url);
            println!(
                "accounts: {} ({})",
                config.accounts.len(),
                config
                    .accounts
                    .iter()
                    .map(|a| a.id.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            println!(
                "features: {}",
                serde_json::to_string(&config.features).unwrap_or_default()
            );
            println!("protocol: {}:{}", config.host, config.port);
            println!(
                "native: {}:{} (enabled={})",
                config.native_host, config.native_port, config.features.native
            );
        }
        Err(error) => {
            println!("config: ERROR: {error}");
            return Err(error.clone());
        }
    }
    let state_path = default_state_path();
    println!(
        "state file: {} ({})",
        state_path.display(),
        if state_path.exists() {
            "present"
        } else {
            "not created yet"
        }
    );
    let events_path = state_path.with_file_name("events.jsonl");
    println!(
        "events file: {} ({})",
        events_path.display(),
        if events_path.exists() {
            "present"
        } else {
            "not created yet"
        }
    );
    let cli_auth = commandcode_fleet_proxy::config::home_dir()
        .join(".commandcode")
        .join("auth.json");
    println!(
        "command-code CLI auth: {} ({})",
        cli_auth.display(),
        if cli_auth.exists() { "present" } else { "absent" }
    );
    let target = resolve_remote(args);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| error.to_string())?;
    match client.get(format!("{}/healthz", target.base_url)).send().await {
        Ok(response) => println!(
            "proxy: reachable at {} (HTTP {})",
            target.base_url,
            response.status().as_u16()
        ),
        Err(error) => println!("proxy: unreachable at {} ({error})", target.base_url),
    }
    if args.live {
        let config = config_result?;
        let account = config
            .accounts
            .first()
            .ok_or("live check requires at least one configured account")?;
        let key = account.resolve_key();
        let base = config.base_url.trim_end_matches('/');
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|error| error.to_string())?;
        let models_response = commandcode_fleet_proxy::cli_headers::apply(
            client.get(format!("{base}/provider/v1/models")).bearer_auth(&key),
        )
        .send()
        .await
        .map_err(|error| format!("live models check failed: {error}"))?;
        if !models_response.status().is_success() {
            return Err(format!(
                "live models check failed: HTTP {}",
                models_response.status().as_u16()
            ));
        }
        let models: Value = models_response.json().await.unwrap_or(Value::Null);
        let count = models
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| models.get("models").and_then(Value::as_array))
            .map(Vec::len);
        println!(
            "live models: ok{}",
            count.map(|n| format!(" ({n} models)")).unwrap_or_default()
        );
        let usage_response = commandcode_fleet_proxy::cli_headers::apply(
            client.get(format!("{base}/v1/usage/summary")).bearer_auth(&key),
        )
        .send()
        .await
        .map_err(|error| format!("live usage summary check failed: {error}"))?;
        if !usage_response.status().is_success() {
            return Err(format!(
                "live usage summary check failed: HTTP {}",
                usage_response.status().as_u16()
            ));
        }
        println!("live usage summary: ok");
        println!("live auth: ok (account {})", account.id);
    }
    Ok(())
}

async fn run() -> Result<(), String> {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    match raw_args.first().map(String::as_str) {
        Some("warp") => {
            let code = warp(&raw_args[1..])?;
            if code != 0 {
                std::process::exit(code);
            }
            return Ok(());
        }
        Some(command)
            if matches!(
                command,
                "status"
                    | "accounts"
                    | "usage"
                    | "metrics"
                    | "use"
                    | "enable"
                    | "disable"
                    | "reset"
                    | "stats"
                    | "init"
                    | "setup"
                    | "doctor"
            ) =>
        {
            return management_command(command, &raw_args[1..]).await;
        }
        _ => {}
    }

    let mut config_path: Option<PathBuf> = None;
    let mut state_path: Option<PathBuf> = None;
    let mut host_override: Option<String> = None;
    let mut port_override: Option<u16> = None;
    let mut native_host_override: Option<String> = None;
    let mut native_port_override: Option<u16> = None;
    let mut enable: Vec<String> = Vec::new();
    let mut disable: Vec<String> = Vec::new();
    let mut args = raw_args.into_iter();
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
            "--host" => {
                host_override = Some(args.next().ok_or("--host requires a value")?);
            }
            "--port" => {
                let value = args.next().ok_or("--port requires a value")?;
                port_override = Some(
                    value
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --port value: {value}"))?,
                );
            }
            "--native-host" => {
                native_host_override = Some(args.next().ok_or("--native-host requires a value")?);
            }
            "--native-port" => {
                let value = args.next().ok_or("--native-port requires a value")?;
                native_port_override = Some(
                    value
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --native-port value: {value}"))?,
                );
            }
            "--enable" => {
                let value = args.next().ok_or("--enable requires a feature list")?;
                enable.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string),
                );
            }
            "--disable" => {
                let value = args.next().ok_or("--disable requires a feature list")?;
                disable.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string),
                );
            }
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "-V" | "--version" => {
                println!("commandcode-fleet {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other} (try --help)")),
        }
    }

    let mut config = Config::load(config_path.as_deref())?;
    let host_overridden = host_override.is_some();
    if let Some(host) = host_override {
        config.host = host;
    }
    if let Some(port) = port_override {
        config.port = port;
    }
    if let Some(host) = native_host_override {
        config.native_host = host;
    } else if host_overridden && env::var("COMMANDCODE_FLEET_NATIVE_HOST").is_err() {
        config.native_host = config.host.clone();
    }
    if let Some(port) = native_port_override {
        config.native_port = port;
        if port == 0 {
            config.features.native = false;
        }
    }
    for name in enable {
        config.set_feature(&name, true)?;
    }
    for name in disable {
        config.set_feature(&name, false)?;
    }

    let protocol_address = format!("{}:{}", config.host, config.port);
    let state_path = state_path.unwrap_or_else(default_state_path);
    let pool = Arc::new(Pool::new(state_path));
    if !config.events_log {
        pool.disable_events();
    }
    pool.set_events_max_bytes(config.events_max_bytes);
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .default_headers(commandcode_fleet_proxy::cli_headers::default_headers());
    if config.http1 {
        builder = builder.http1_only();
    }
    if config.stream_idle_timeout_secs > 0 {
        builder = builder.read_timeout(Duration::from_secs(config.stream_idle_timeout_secs));
    }
    let client = builder
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let reload_path = Some(config_path.clone().unwrap_or_else(default_config_path));
    let state = AppState::new(config, pool.clone(), client.clone()).with_config_path(reload_path);

    let protocol_listener = tokio::net::TcpListener::bind(&protocol_address)
        .await
        .map_err(|error| format!("failed to bind {protocol_address}: {error}"))?;

    let native_task = if state.config().features.native && state.config().native_port > 0 {
        let native_address = format!("{}:{}", state.config().native_host, state.config().native_port);
        let native_listener = tokio::net::TcpListener::bind(&native_address)
            .await
            .map_err(|error| format!("failed to bind {native_address}: {error}"))?;
        println!("commandcode-fleet native passthrough listening on http://{native_address}");
        let native_app = native::app(state.clone());
        Some(tokio::spawn(async move {
            if let Err(error) = axum::serve(native_listener, native_app)
                .with_graceful_shutdown(shutdown_signal())
                .await
            {
                eprintln!("commandcode-fleet native server error: {error}");
            }
        }))
    } else {
        None
    };

    if state.config().features.usage && state.config().features.usage_poll {
        usage::spawn_usage_poller(state.config(), pool, client);
    }

    #[cfg(unix)]
    {
        let reload_state = state.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            if let Ok(mut stream) = signal(SignalKind::hangup()) {
                while stream.recv().await.is_some() {
                    match reload_state.reload() {
                        Ok(()) => eprintln!("[proxy] config reloaded from disk"),
                        Err(error) => eprintln!("[proxy] config reload failed: {error}"),
                    }
                }
            }
        });
    }

    println!("commandcode-fleet listening on http://{protocol_address}");
    let result = axum::serve(protocol_listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| format!("server error: {error}"));
    if let Some(task) = native_task {
        task.abort();
    }
    result
}
