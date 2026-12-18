use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where an account's API key comes from; dynamic sources re-resolve per request.
#[derive(Clone, Debug)]
pub enum KeySource {
    Literal,
    File(PathBuf),
    Env(String),
    CliAuth(PathBuf),
}

/// One Command Code account the proxy can rotate through.
#[derive(Clone)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub api_key: String,
    /// Optional allowlist of model IDs this account may serve; empty = all.
    pub models: Vec<String>,
    pub source: KeySource,
}

fn valid_key(raw: &str) -> Option<String> {
    let key = raw.trim();
    if key.is_empty() || !key.is_ascii() || key.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    Some(key.to_string())
}

pub fn read_cli_auth_key(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    fn find_key(value: &serde_json::Value, depth: usize) -> Option<String> {
        if depth > 4 {
            return None;
        }
        match value {
            serde_json::Value::Object(map) => {
                for field in ["apiKey", "api_key", "key", "token", "accessToken", "access_token"] {
                    if let Some(text) = map.get(field).and_then(serde_json::Value::as_str) {
                        if let Some(key) = valid_key(text) {
                            return Some(key);
                        }
                    }
                }
                if let Some(provider) = map.get("commandcode").or_else(|| map.get("commandCode")) {
                    if let Some(found) = find_key(provider, depth + 1) {
                        return Some(found);
                    }
                }
                map.values().find_map(|child| find_key(child, depth + 1))
            }
            serde_json::Value::Array(items) => items.iter().find_map(|child| find_key(child, depth + 1)),
            _ => None,
        }
    }
    find_key(&value, 0)
}

impl Account {
    /// Resolve the current key, reloading file/env/CLI-auth sources when configured.
    pub fn resolve_key(&self) -> String {
        let candidate = match &self.source {
            KeySource::Literal => None,
            KeySource::File(path) => fs::read_to_string(path).ok().and_then(|raw| valid_key(&raw)),
            KeySource::Env(name) => env::var(name).ok().and_then(|raw| valid_key(&raw)),
            KeySource::CliAuth(path) => read_cli_auth_key(path),
        };
        candidate.unwrap_or_else(|| self.api_key.clone())
    }
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("api_key", &"***")
            .finish()
    }
}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

/// Feature switches. Every endpoint group and optional subsystem can be
/// disabled from config, environment or CLI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Features {
    /// Anthropic-compatible `POST /v1/messages`.
    #[serde(default = "default_true")]
    pub anthropic: bool,
    /// OpenAI-compatible `/v1/chat/completions`, `/v1/responses`, `/v1/models`.
    #[serde(default = "default_true")]
    pub openai: bool,
    /// Gemini-compatible `/v1beta/models/...:generateContent`.
    #[serde(default = "default_true")]
    pub gemini: bool,
    /// Ollama-compatible `/api/chat`, `/api/generate`, `/api/tags`.
    #[serde(default = "default_true")]
    pub ollama: bool,
    /// Native Command Code passthrough listener.
    #[serde(default = "default_true")]
    pub native: bool,
    /// Per-account usage ledger and `GET /usage`.
    #[serde(default = "default_true")]
    pub usage: bool,
    /// Optional background polling of `/v1/usage/summary` per account.
    #[serde(default = "default_false", alias = "usagePoll")]
    pub usage_poll: bool,
    /// Local CA + HTTPS interception listener for hardcoded Command Code desktop builds.
    #[serde(default = "default_false")]
    pub mitm: bool,
}

impl Default for Features {
    fn default() -> Self {
        Features {
            anthropic: true,
            openai: true,
            gemini: true,
            ollama: true,
            native: true,
            usage: true,
            usage_poll: false,
            mitm: false,
        }
    }
}

impl Features {
    pub fn none() -> Self {
        Features {
            anthropic: false,
            openai: false,
            gemini: false,
            ollama: false,
            native: false,
            usage: false,
            usage_poll: false,
            mitm: false,
        }
    }

    pub fn set(&mut self, name: &str, enabled: bool) -> Result<(), String> {
        let normalized = name.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "anthropic" => self.anthropic = enabled,
            "openai" => self.openai = enabled,
            "gemini" => self.gemini = enabled,
            "ollama" => self.ollama = enabled,
            "native" => self.native = enabled,
            "usage" => self.usage = enabled,
            "usage_poll" | "poll" => self.usage_poll = enabled,
            "mitm" | "tls" => self.mitm = enabled,
            "all" => {
                self.anthropic = enabled;
                self.openai = enabled;
                self.gemini = enabled;
                self.ollama = enabled;
                self.native = enabled;
                self.usage = enabled;
                self.usage_poll = enabled;
                self.mitm = enabled;
            }
            other => {
                return Err(format!(
                "unknown feature: {other} (valid: anthropic, openai, gemini, ollama, native, usage, usage_poll, mitm, all)"
            ))
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Config {
    pub base_url: String,
    pub host: String,
    pub port: u16,
    pub http1: bool,
    pub accounts: Vec<Account>,
    pub features: Features,
    pub native_host: String,
    pub native_port: u16,
    pub mitm_host: String,
    pub mitm_port: u16,
    pub usage_poll_interval_secs: u64,
    /// Client model id → upstream Command Code model id for protocol endpoints.
    pub model_map: HashMap<String, String>,
    /// Optional token required on proxy endpoints (health and dashboard stay open).
    pub client_token: Option<String>,
    /// Log native passthrough route policy decisions.
    pub native_audit: bool,
    /// Append per-request usage events beside the state file (`events.jsonl`).
    pub events_log: bool,
    /// Rotate `events.jsonl` once it grows past this many bytes (0 = no rotation).
    pub events_max_bytes: u64,
    /// Upstream read/stream idle timeout in seconds (0 disables).
    pub stream_idle_timeout_secs: u64,
    /// Optional per-model pricing in USD per million tokens for cost estimates.
    pub pricing: HashMap<String, ModelPrice>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ModelPrice {
    #[serde(default, alias = "inputPerMillion")]
    pub input_per_million: f64,
    #[serde(default, alias = "outputPerMillion")]
    pub output_per_million: f64,
    #[serde(default, alias = "cacheReadPerMillion")]
    pub cache_read_per_million: Option<f64>,
    #[serde(default, alias = "reasoningPerMillion")]
    pub reasoning_per_million: Option<f64>,
}

impl Config {
    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id == id)
    }

    pub fn account_ids(&self) -> Vec<String> {
        self.accounts.iter().map(|account| account.id.clone()).collect()
    }

    pub fn account_ids_for_model(&self, model: &str) -> Vec<String> {
        self.accounts
            .iter()
            .filter(|account| {
                model.is_empty()
                    || account.models.is_empty()
                    || account.models.iter().any(|entry| entry == "*" || entry == model)
            })
            .map(|account| account.id.clone())
            .collect()
    }

    pub fn account_map(&self) -> HashMap<String, Account> {
        self.accounts
            .iter()
            .map(|account| (account.id.clone(), account.clone()))
            .collect()
    }

    pub fn set_feature(&mut self, name: &str, enabled: bool) -> Result<(), String> {
        self.features.set(name, enabled)
    }

    pub fn map_model<'a>(&'a self, model: &'a str) -> &'a str {
        self.model_map.get(model).map(String::as_str).unwrap_or(model)
    }
}

#[derive(Deserialize, Default)]
struct FileConfig {
    #[serde(default, alias = "baseURL")]
    base_url: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    http1: Option<bool>,
    #[serde(default)]
    accounts: Vec<AccountConfig>,
    #[serde(default)]
    features: Option<Features>,
    #[serde(default, alias = "nativeHost")]
    native_host: Option<String>,
    #[serde(default, alias = "nativePort")]
    native_port: Option<u16>,
    #[serde(default, alias = "mitmHost")]
    mitm_host: Option<String>,
    #[serde(default, alias = "mitmPort")]
    mitm_port: Option<u16>,
    #[serde(default, alias = "usagePollIntervalSecs")]
    usage_poll_interval_secs: Option<u64>,
    #[serde(default, alias = "modelMap")]
    model_map: HashMap<String, String>,
    #[serde(default, alias = "clientToken")]
    client_token: Option<String>,
    #[serde(default, alias = "clientTokenEnv")]
    client_token_env: Option<String>,
    #[serde(default, alias = "nativeAudit")]
    native_audit: Option<bool>,
    #[serde(default, alias = "eventsLog")]
    events_log: Option<bool>,
    #[serde(default, alias = "eventsMaxBytes")]
    events_max_bytes: Option<u64>,
    #[serde(default, alias = "streamIdleTimeoutSecs")]
    stream_idle_timeout_secs: Option<u64>,
    #[serde(default)]
    pricing: HashMap<String, ModelPrice>,
}

#[derive(Deserialize)]
struct AccountConfig {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default, alias = "apiKey")]
    api_key: Option<String>,
    #[serde(default, alias = "apiKeyEnv")]
    api_key_env: Option<String>,
    #[serde(default, alias = "apiKeyFile")]
    api_key_file: Option<String>,
    #[serde(default)]
    models: Vec<String>,
}

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn cache_root() -> PathBuf {
    if let Ok(dir) = env::var("COMMANDCODE_FLEET_STATE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("commandcode-fleet")
}

pub fn default_state_path() -> PathBuf {
    cache_root().join("proxy").join("state.json")
}

pub fn default_config_path() -> PathBuf {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("commandcode-fleet").join("proxy.json")
}

fn cli_account_from_auth_file() -> Option<Account> {
    let path = home_dir().join(".commandcode").join("auth.json");
    let key = read_cli_auth_key(&path)?;
    Some(Account {
        id: "commandcode-cli".to_string(),
        label: "Command Code CLI".to_string(),
        api_key: key,
        models: Vec::new(),
        source: KeySource::CliAuth(path),
    })
}

fn env_accounts() -> Vec<AccountConfig> {
    if let Ok(list) = env::var("COMMANDCODE_API_KEYS") {
        let entries: Vec<AccountConfig> = list
            .split(',')
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .enumerate()
            .map(|(index, key)| AccountConfig {
                id: format!("account-{}", index + 1),
                label: Some(format!("Command Code {}", index + 1)),
                api_key: Some(key.to_string()),
                api_key_env: None,
                api_key_file: None,
                models: Vec::new(),
            })
            .collect();
        if !entries.is_empty() {
            return entries;
        }
    }
    for env_name in ["COMMANDCODE_API_KEY", "COMMAND_CODE_API_KEY"] {
        if let Ok(key) = env::var(env_name) {
            if !key.trim().is_empty() {
                return vec![AccountConfig {
                    id: "main".to_string(),
                    label: Some("Command Code".to_string()),
                    api_key: Some(key),
                    api_key_env: None,
                    api_key_file: None,
                    models: Vec::new(),
                }];
            }
        }
    }
    Vec::new()
}

impl Config {
    /// Load configuration from `config_path` (when present), falling back to
    /// `COMMANDCODE_API_KEYS` / `COMMANDCODE_API_KEY` environment variables.
    pub fn load(config_path: Option<&Path>) -> Result<Config, String> {
        let path = config_path.map(Path::to_path_buf).unwrap_or_else(default_config_path);

        let file: FileConfig = if path.exists() {
            let raw =
                fs::read_to_string(&path).map_err(|error| format!("failed to read {}: {error}", path.display()))?;
            serde_json::from_str(&raw).map_err(|error| format!("invalid JSON in {}: {error}", path.display()))?
        } else {
            FileConfig {
                accounts: env_accounts(),
                ..FileConfig::default()
            }
        };

        let mut accounts = Vec::new();
        for entry in file.accounts {
            let (key, source) = if let Some(value) = entry.api_key {
                (value, KeySource::Literal)
            } else if let Some(path) = entry.api_key_file.as_deref() {
                let expanded = if let Some(rest) = path.strip_prefix("~/") {
                    home_dir().join(rest)
                } else {
                    PathBuf::from(path)
                };
                let raw = fs::read_to_string(&expanded).map_err(|error| {
                    format!(
                        "account {}: failed to read apiKeyFile {}: {error}",
                        entry.id,
                        expanded.display()
                    )
                })?;
                (raw, KeySource::File(expanded))
            } else {
                let env_name = entry
                    .api_key_env
                    .clone()
                    .unwrap_or_else(|| "COMMANDCODE_API_KEY".to_string());
                let raw = env::var(&env_name)
                    .map_err(|_| format!("account {}: environment variable {env_name} is not set", entry.id))?;
                (raw, KeySource::Env(env_name))
            };
            let Some(key) = valid_key(&key) else {
                return Err(format!(
                    "account {}: API key is empty or contains characters that cannot be sent in an HTTP header",
                    entry.id
                ));
            };
            accounts.push(Account {
                id: entry.id.clone(),
                label: entry.label.unwrap_or_else(|| entry.id.clone()),
                api_key: key,
                models: entry.models,
                source,
            });
        }
        if accounts.is_empty() {
            if let Some(cli_account) = cli_account_from_auth_file() {
                accounts.push(cli_account);
            }
        }
        if accounts.is_empty() {
            return Err(format!(
                "no accounts configured: create {} with {{\"accounts\":[...]}} or set COMMANDCODE_API_KEYS",
                path.display()
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for account in &accounts {
            if !seen.insert(account.id.clone()) {
                return Err(format!("duplicate account id: {}", account.id));
            }
        }

        let host = env::var("COMMANDCODE_FLEET_PROXY_HOST")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.host)
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = env::var("COMMANDCODE_FLEET_PROXY_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .or(file.port)
            .unwrap_or(8787);

        let native_host = env::var("COMMANDCODE_FLEET_NATIVE_HOST")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.native_host)
            .unwrap_or_else(|| host.clone());
        let native_port = env::var("COMMANDCODE_FLEET_NATIVE_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .or(file.native_port)
            .unwrap_or(8788);
        let mitm_host = env::var("COMMANDCODE_FLEET_MITM_HOST")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.mitm_host)
            .unwrap_or_else(|| host.clone());
        let mitm_port = env::var("COMMANDCODE_FLEET_MITM_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .or(file.mitm_port)
            .unwrap_or(0);
        let usage_poll_interval_secs = env::var("COMMANDCODE_FLEET_USAGE_POLL_INTERVAL_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .or(file.usage_poll_interval_secs)
            .unwrap_or(300);

        let mut features = file.features.unwrap_or_default();
        if let Ok(raw) = env::var("COMMANDCODE_FLEET_FEATURES") {
            if !raw.trim().is_empty() {
                let mut enabled = Features::none();
                for name in raw.split(',') {
                    if name.trim().is_empty() {
                        continue;
                    }
                    enabled.set(name, true)?;
                }
                features = enabled;
            }
        }
        let client_token = match file.client_token {
            Some(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
            _ => {
                let env_name = file
                    .client_token_env
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "COMMANDCODE_FLEET_CLIENT_TOKEN".to_string());
                env::var(&env_name)
                    .ok()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            }
        };
        let native_audit = env::var("COMMANDCODE_FLEET_NATIVE_AUDIT")
            .ok()
            .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .or(file.native_audit)
            .unwrap_or(false);
        let events_log = env::var("COMMANDCODE_FLEET_EVENTS_LOG")
            .ok()
            .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .or(file.events_log)
            .unwrap_or(true);
        let events_max_bytes = env::var("COMMANDCODE_FLEET_EVENTS_MAX_BYTES")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .or(file.events_max_bytes)
            .unwrap_or(10 * 1024 * 1024);
        let stream_idle_timeout_secs = env::var("COMMANDCODE_FLEET_STREAM_IDLE_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .or(file.stream_idle_timeout_secs)
            .unwrap_or(300);
        let pricing = file.pricing;
        let model_map = file
            .model_map
            .into_iter()
            .map(|(from, to)| (from.trim().to_string(), to.trim().to_string()))
            .filter(|(from, to)| !from.is_empty() && !to.is_empty())
            .collect();

        Ok(Config {
            base_url: file
                .base_url
                .unwrap_or_else(|| "https://api.commandcode.ai".to_string())
                .trim_end_matches('/')
                .to_string(),
            host,
            port,
            http1: file.http1.unwrap_or(false),
            accounts,
            features,
            native_host,
            native_port,
            mitm_host,
            mitm_port,
            usage_poll_interval_secs,
            model_map,
            client_token,
            native_audit,
            events_log,
            events_max_bytes,
            stream_idle_timeout_secs,
            pricing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_default_and_toggle() {
        let mut features = Features::default();
        assert!(features.openai);
        assert!(!features.usage_poll);
        features.set("openai", false).unwrap();
        assert!(!features.openai);
        features.set("all", false).unwrap();
        assert_eq!(features, Features::none());
        features.set("gemini", true).unwrap();
        assert!(features.gemini);
        assert!(features.set("bogus", true).is_err());
    }

    #[test]
    fn loads_features_model_map_and_client_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("proxy.json");
        std::fs::write(
            &path,
            r#"{
                "base_url": "http://upstream.test",
                "native_port": 9999,
                "features": {"anthropic": false, "usage": true},
                "model_map": {"client-model": "upstream-model"},
                "client_token": "secret",
                "native_audit": true,
                "events_max_bytes": 12345,
                "stream_idle_timeout_secs": 45,
                "pricing": {"upstream-model": {"input_per_million": 1.5, "output_per_million": 4.0, "reasoning_per_million": 6.0}},
                "accounts": [{"id": "main", "apiKey": "key", "models": ["upstream-model"]}]
            }"#,
        )
        .unwrap();
        let config = Config::load(Some(&path)).unwrap();
        assert_eq!(config.base_url, "http://upstream.test");
        assert_eq!(config.native_port, 9999);
        assert!(!config.features.anthropic);
        assert!(config.features.usage);
        assert_eq!(config.map_model("client-model"), "upstream-model");
        assert_eq!(config.map_model("other"), "other");
        assert_eq!(config.client_token.as_deref(), Some("secret"));
        assert!(config.native_audit);
        assert!(config.events_log);
        assert_eq!(config.events_max_bytes, 12345);
        assert_eq!(config.stream_idle_timeout_secs, 45);
        assert_eq!(config.pricing["upstream-model"].input_per_million, 1.5);
        assert_eq!(config.pricing["upstream-model"].reasoning_per_million, Some(6.0));
        assert_eq!(config.account_ids_for_model("upstream-model"), vec!["main"]);
        assert!(config.account_ids_for_model("other-model").is_empty());
    }

    #[test]
    fn file_backed_account_refreshes_key_without_restart() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("key.txt");
        std::fs::write(&key_path, "first-key\n").unwrap();
        let config_path = dir.path().join("proxy.json");
        std::fs::write(
            &config_path,
            serde_json::json!({
                "accounts": [{"id": "file", "apiKeyFile": key_path}]
            })
            .to_string(),
        )
        .unwrap();
        let config = Config::load(Some(&config_path)).unwrap();
        assert_eq!(config.accounts[0].resolve_key(), "first-key");
        std::fs::write(&key_path, "second-key").unwrap();
        assert_eq!(config.accounts[0].resolve_key(), "second-key");
    }
}
