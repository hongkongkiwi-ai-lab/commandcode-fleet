use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One Command Code account the proxy can rotate through.
#[derive(Clone)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub api_key: String,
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

pub struct Config {
    pub base_url: String,
    pub host: String,
    pub port: u16,
    pub http1: bool,
    pub accounts: Vec<Account>,
}

impl Config {
    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id == id)
    }

    pub fn account_ids(&self) -> Vec<String> {
        self.accounts.iter().map(|account| account.id.clone()).collect()
    }

    pub fn account_map(&self) -> HashMap<String, Account> {
        self.accounts
            .iter()
            .map(|account| (account.id.clone(), account.clone()))
            .collect()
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
}

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn cache_root() -> PathBuf {
    if let Ok(dir) = env::var("MULTI_COMMANDCODE_STATE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("multi-commandcode-provider")
}

pub fn default_state_path() -> PathBuf {
    cache_root().join("proxy").join("state.json")
}

pub fn default_config_path() -> PathBuf {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("multi-commandcode-provider").join("proxy.json")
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
            })
            .collect();
        if !entries.is_empty() {
            return entries;
        }
    }
    if let Ok(key) = env::var("COMMANDCODE_API_KEY") {
        if !key.trim().is_empty() {
            return vec![AccountConfig {
                id: "main".to_string(),
                label: Some("Command Code".to_string()),
                api_key: Some(key),
                api_key_env: None,
            }];
        }
    }
    Vec::new()
}

impl Config {
    /// Load configuration from `config_path` (when present), falling back to
    /// `COMMANDCODE_API_KEYS` / `COMMANDCODE_API_KEY` environment variables.
    pub fn load(config_path: Option<&Path>) -> Result<Config, String> {
        let path = config_path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_config_path);

        let file: FileConfig = if path.exists() {
            let raw = fs::read_to_string(&path)
                .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
            serde_json::from_str(&raw)
                .map_err(|error| format!("invalid JSON in {}: {error}", path.display()))?
        } else {
            FileConfig {
                accounts: env_accounts(),
                ..FileConfig::default()
            }
        };

        let mut accounts = Vec::new();
        for entry in file.accounts {
            let key = if let Some(value) = entry.api_key {
                value
            } else {
                let env_name = entry
                    .api_key_env
                    .clone()
                    .unwrap_or_else(|| "COMMANDCODE_API_KEY".to_string());
                env::var(&env_name)
                    .map_err(|_| format!("account {}: environment variable {env_name} is not set", entry.id))?
            };
            let key = key.trim().to_string();
            if key.is_empty() || !key.is_ascii() || key.chars().any(|c| c.is_control() || c == ' ') {
                return Err(format!(
                    "account {}: API key is empty or contains characters that cannot be sent in an HTTP header",
                    entry.id
                ));
            }
            accounts.push(Account {
                id: entry.id.clone(),
                label: entry.label.unwrap_or_else(|| entry.id.clone()),
                api_key: key,
            });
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

        let host = env::var("MULTI_COMMANDCODE_PROXY_HOST")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.host)
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = env::var("MULTI_COMMANDCODE_PROXY_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .or(file.port)
            .unwrap_or(8787);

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
        })
    }
}
