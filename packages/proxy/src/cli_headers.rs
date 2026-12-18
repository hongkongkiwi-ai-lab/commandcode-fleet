use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};

pub const DEFAULT_CLI_VERSION: &str = "1.74.0";

pub fn cli_version() -> String {
    std::env::var("COMMANDCODE_FLEET_CLI_VERSION")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_CLI_VERSION.to_string())
}

pub fn default_headers() -> HeaderMap {
    let version = cli_version();
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&version) {
        headers.insert("x-command-code-version", value);
    }
    headers.insert("x-cli-environment", HeaderValue::from_static("production"));
    headers.insert("x-co-flag", HeaderValue::from_static("false"));
    if let Ok(value) = HeaderValue::from_str(&format!("command-code/{version}")) {
        headers.insert(USER_AGENT, value);
    }
    headers
}

/// Add Command Code CLI compatibility headers unless already present.
pub fn apply(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let mut next = builder;
    for (name, value) in default_headers() {
        if let Some(name) = name {
            next = next.header(name, value);
        }
    }
    next
}
