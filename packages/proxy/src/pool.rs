use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::classify::{classify_failure, now_ms, Classification, FailureInfo, Kind};

const INTEGRATION: &str = "commandcode";
const USAGE_PERSIST_EVERY: u64 = 25;
const USAGE_PERSIST_INTERVAL_MS: u64 = 5_000;
const SESSION_TTL_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct QuotaState {
    until_ms: u64,
    reason: String,
    updated_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageTotals {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct UsageDelta {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub fetched_at_ms: u64,
    pub summary: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageEntry {
    pub id: String,
    pub label: String,
    pub current: bool,
    pub usage: UsageTotals,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub models: HashMap<String, UsageTotals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_summary: Option<UsageSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageReport {
    pub accounts: Vec<UsageEntry>,
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct AccountState {
    disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    disabled_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disabled_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cooldown_until_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cooldown_reason: Option<String>,
    quota: HashMap<String, QuotaState>,
    /// Models this account's plan cannot serve (model -> reason).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    blocked_models: HashMap<String, String>,
    usage: UsageTotals,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    models: HashMap<String, UsageTotals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage_summary: Option<UsageSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct SessionBinding {
    account_id: String,
    updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct IntegrationState {
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<String>,
    accounts: HashMap<String, AccountState>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    sessions: HashMap<String, SessionBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct PoolState {
    version: u32,
    integrations: HashMap<String, IntegrationState>,
}

impl Default for PoolState {
    fn default() -> Self {
        PoolState {
            version: 1,
            integrations: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusEntry {
    pub id: String,
    pub label: String,
    pub current: bool,
    pub healthy: bool,
    pub disabled: bool,
    pub reason: Option<String>,
    pub until_ms: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_models: Vec<String>,
}

pub struct Pool {
    path: PathBuf,
    events_path: PathBuf,
    state: Mutex<PoolState>,
    usage_dirty: AtomicBool,
    usage_writes: AtomicU64,
    last_usage_persist_ms: AtomicU64,
    events_enabled: AtomicBool,
    events_max_bytes: AtomicU64,
}

fn ensure_integration(state: &mut PoolState) -> &mut IntegrationState {
    state.integrations.entry(INTEGRATION.to_string()).or_default()
}

fn account_health(
    state: &mut PoolState,
    account_id: &str,
    model: &str,
    now: u64,
) -> (bool, Option<String>, Option<u64>) {
    let integration = ensure_integration(state);
    let account = integration.accounts.entry(account_id.to_string()).or_default();
    if account.disabled {
        return (
            false,
            account.disabled_reason.clone().or(Some("disabled".to_string())),
            None,
        );
    }
    if let Some(until) = account.cooldown_until_ms {
        if until > now {
            return (
                false,
                account.cooldown_reason.clone().or(Some("cooldown".to_string())),
                Some(until),
            );
        }
    }
    if !model.is_empty() && (account.blocked_models.contains_key(model) || account.blocked_models.contains_key("*")) {
        return (
            false,
            account
                .blocked_models
                .get(model)
                .or_else(|| account.blocked_models.get("*"))
                .cloned()
                .or(Some("model-not-in-plan".to_string())),
            None,
        );
    }
    for scope in ["*", model] {
        if let Some(quota) = account.quota.get(scope) {
            if quota.until_ms > now {
                return (false, Some(quota.reason.clone()), Some(quota.until_ms));
            }
        }
    }
    (true, None, None)
}

impl Pool {
    pub fn new(path: PathBuf) -> Self {
        let state = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PoolState>(&raw).ok())
            .unwrap_or_default();
        Pool {
            events_path: path.with_file_name("events.jsonl"),
            path,
            state: Mutex::new(state),
            usage_dirty: AtomicBool::new(false),
            usage_writes: AtomicU64::new(0),
            last_usage_persist_ms: AtomicU64::new(0),
            events_enabled: AtomicBool::new(true),
            events_max_bytes: AtomicU64::new(10 * 1024 * 1024),
        }
    }

    pub fn disable_events(&self) {
        self.events_enabled.store(false, Ordering::Relaxed);
    }

    pub fn enable_events(&self) {
        self.events_enabled.store(true, Ordering::Relaxed);
    }

    pub fn set_events_max_bytes(&self, bytes: u64) {
        self.events_max_bytes.store(bytes, Ordering::Relaxed);
    }

    fn append_event(&self, event: &serde_json::Value) {
        if !self.events_enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(parent) = self.events_path.parent() else {
            return;
        };
        if let Err(error) = fs::create_dir_all(parent) {
            eprintln!(
                "[proxy] failed to create events directory {}: {error}",
                parent.display()
            );
            return;
        }
        let Ok(mut line) = serde_json::to_string(event) else {
            return;
        };
        line.push('\n');
        let max_bytes = self.events_max_bytes.load(Ordering::Relaxed);
        if max_bytes > 0 {
            if let Ok(metadata) = fs::metadata(&self.events_path) {
                if metadata.len().saturating_add(line.len() as u64) > max_bytes {
                    let rotated = self.events_path.with_extension("jsonl.1");
                    let _ = fs::remove_file(&rotated);
                    if let Err(error) = fs::rename(&self.events_path, &rotated) {
                        eprintln!("[proxy] failed to rotate event log: {error}");
                    }
                }
            }
        }
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Err(error) = options
            .open(&self.events_path)
            .and_then(|mut file| file.write_all(line.as_bytes()))
        {
            eprintln!("[proxy] failed to append event {}: {error}", self.events_path.display());
        }
    }

    fn persist_locked(&self, state: &PoolState) {
        let Some(parent) = self.path.parent() else {
            eprintln!("[proxy] state path has no parent directory: {}", self.path.display());
            return;
        };
        if let Err(error) = fs::create_dir_all(parent) {
            eprintln!("[proxy] failed to create state directory {}: {error}", parent.display());
            return;
        }
        let Ok(serialized) = serde_json::to_string_pretty(state) else {
            eprintln!("[proxy] failed to serialize state");
            return;
        };
        let tmp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        let write_result = {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(&tmp).and_then(|mut file| {
                file.write_all(serialized.as_bytes())?;
                file.write_all(b"\n")?;
                Ok(())
            })
        };
        if let Err(error) = write_result {
            eprintln!("[proxy] failed to write state {}: {error}", tmp.display());
            return;
        }
        if let Err(error) = fs::rename(&tmp, &self.path) {
            eprintln!("[proxy] failed to replace state {}: {error}", self.path.display());
        }
    }

    /// Healthy accounts in sticky-drain order (current first, then wrap).
    /// Falls back to the sticky order when every account is blocked so the
    /// caller surfaces the upstream error.
    pub fn order_ids(&self, account_ids: &[String], model: &str) -> Vec<String> {
        self.order_ids_with_session(account_ids, model, None)
    }

    /// Same as {@link order_ids}, but a bound session starts from its account
    /// when that account is still present and healthy for this model.
    pub fn order_ids_with_session(&self, account_ids: &[String], model: &str, session: Option<&str>) -> Vec<String> {
        if account_ids.is_empty() {
            return Vec::new();
        }
        let now = now_ms();
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let integration = ensure_integration(&mut state);
        let current = integration.current.clone();
        let session_account = session
            .and_then(|key| integration.sessions.get(key))
            .filter(|binding| now.saturating_sub(binding.updated_at_ms) <= SESSION_TTL_MS)
            .map(|binding| binding.account_id.clone())
            .filter(|id| account_ids.iter().any(|account| account == id));
        let sticky = match session_account.or(current) {
            Some(ref id) if account_ids.iter().any(|account| account == id) => id.clone(),
            _ => account_ids[0].clone(),
        };
        let start_index = account_ids.iter().position(|account| account == &sticky).unwrap_or(0);
        let ordered: Vec<String> = account_ids[start_index..]
            .iter()
            .chain(account_ids[..start_index].iter())
            .cloned()
            .collect();
        let healthy: Vec<String> = ordered
            .iter()
            .filter(|id| account_health(&mut state, id, model, now).0)
            .cloned()
            .collect();
        let chosen = healthy.first().cloned().or_else(|| ordered.first().cloned());
        if let Some(chosen) = chosen {
            let integration = ensure_integration(&mut state);
            if integration.current.as_deref() != Some(chosen.as_str()) {
                integration.current = Some(chosen);
                self.persist_locked(&state);
            }
        }
        if healthy.is_empty() {
            ordered
        } else {
            healthy
        }
    }

    pub fn record_failure(&self, account_id: &str, model: &str, info: &FailureInfo) -> Option<Classification> {
        let now = now_ms();
        let classification = classify_failure(info, now)?;
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        {
            let integration = ensure_integration(&mut state);
            let account = integration.accounts.entry(account_id.to_string()).or_default();
            account.last_status = if info.status == 0 { None } else { Some(info.status) };
            account.last_error_type = Some(match classification.kind {
                Kind::Disable => "disable".to_string(),
                Kind::ModelBlock => "model-block".to_string(),
                Kind::Quota => "quota".to_string(),
                Kind::Cooldown => "cooldown".to_string(),
            });
            account.last_error_message = Some(classification.message.clone());
            match classification.kind {
                Kind::Disable => {
                    account.disabled = true;
                    account.disabled_reason = Some(classification.reason.clone());
                    account.disabled_at_ms = Some(now);
                    account.cooldown_until_ms = None;
                    account.cooldown_reason = None;
                }
                Kind::ModelBlock => {
                    let scope = if model.is_empty() { "*" } else { model };
                    account
                        .blocked_models
                        .insert(scope.to_string(), classification.reason.clone());
                }
                Kind::Quota => {
                    let mut quota = QuotaState {
                        until_ms: classification.until_ms,
                        reason: classification.reason.clone(),
                        updated_at_ms: now,
                        message: Some(classification.message.clone()),
                    };
                    if quota.until_ms == 0 {
                        quota.until_ms = now + 5 * 60 * 60 * 1000;
                    }
                    account.quota.insert("*".to_string(), quota);
                }
                Kind::Cooldown => {
                    account.cooldown_until_ms = Some(classification.until_ms);
                    account.cooldown_reason = Some(classification.reason.clone());
                }
            }
        }
        self.persist_locked(&state);
        Some(classification)
    }

    pub fn record_success(&self, account_id: &str) {
        self.record_success_with_session(account_id, None);
    }

    pub fn record_success_with_session(&self, account_id: &str, session: Option<&str>) {
        let now = now_ms();
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let integration = ensure_integration(&mut state);
        let mut changed = false;
        if integration.current.as_deref() != Some(account_id) {
            integration.current = Some(account_id.to_string());
            changed = true;
        }
        if let Some(session) = session.filter(|value| !value.trim().is_empty()) {
            integration
                .sessions
                .retain(|_, binding| now.saturating_sub(binding.updated_at_ms) <= SESSION_TTL_MS);
            if integration.sessions.len() >= 4096 && !integration.sessions.contains_key(session) {
                integration.sessions.clear();
            }
            let needs_update = integration
                .sessions
                .get(session)
                .map(|binding| binding.account_id != account_id || now.saturating_sub(binding.updated_at_ms) > 60_000)
                .unwrap_or(true);
            if needs_update {
                integration.sessions.insert(
                    session.to_string(),
                    SessionBinding {
                        account_id: account_id.to_string(),
                        updated_at_ms: now,
                    },
                );
                changed = true;
            }
        }
        if changed {
            self.persist_locked(&state);
        }
    }

    pub fn record_usage(&self, account_id: &str, delta: UsageDelta) {
        self.record_usage_event(account_id, delta, "", "");
    }

    pub fn record_usage_event(&self, account_id: &str, delta: UsageDelta, model: &str, mode: &str) {
        let now = now_ms();
        let writes = self.usage_writes.fetch_add(1, Ordering::Relaxed) + 1;
        let last_persist = self.last_usage_persist_ms.load(Ordering::Relaxed);
        let should_persist =
            writes.is_multiple_of(USAGE_PERSIST_EVERY) || now.saturating_sub(last_persist) >= USAGE_PERSIST_INTERVAL_MS;
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let account = ensure_integration(&mut state)
            .accounts
            .entry(account_id.to_string())
            .or_default();
        let (snapshot, model_snapshot) = {
            let usage = &mut account.usage;
            usage.requests = usage.requests.saturating_add(1);
            usage.input_tokens = usage.input_tokens.saturating_add(delta.input_tokens);
            usage.output_tokens = usage.output_tokens.saturating_add(delta.output_tokens);
            usage.cache_read_tokens = usage.cache_read_tokens.saturating_add(delta.cache_read_tokens);
            usage.reasoning_tokens = usage.reasoning_tokens.saturating_add(delta.reasoning_tokens);
            usage.updated_at_ms = now;
            let snapshot = usage.clone();
            let model_snapshot = if model.is_empty() {
                None
            } else {
                let entry = account.models.entry(model.to_string()).or_default();
                entry.requests = entry.requests.saturating_add(1);
                entry.input_tokens = entry.input_tokens.saturating_add(delta.input_tokens);
                entry.output_tokens = entry.output_tokens.saturating_add(delta.output_tokens);
                entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(delta.cache_read_tokens);
                entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(delta.reasoning_tokens);
                entry.updated_at_ms = now;
                Some(entry.clone())
            };
            (snapshot, model_snapshot)
        };
        self.usage_dirty.store(true, Ordering::Relaxed);
        if should_persist {
            self.persist_locked(&state);
            self.last_usage_persist_ms.store(now, Ordering::Relaxed);
            self.usage_dirty.store(false, Ordering::Relaxed);
        }
        drop(state);
        self.append_event(&serde_json::json!({
            "ts": now,
            "type": "usage",
            "account": account_id,
            "model": model,
            "mode": mode,
            "input_tokens": delta.input_tokens,
            "output_tokens": delta.output_tokens,
            "cache_read_tokens": delta.cache_read_tokens,
            "reasoning_tokens": delta.reasoning_tokens,
            "total_requests": snapshot.requests,
            "total_input_tokens": snapshot.input_tokens,
            "total_output_tokens": snapshot.output_tokens,
            "model_requests": model_snapshot.as_ref().map(|entry| entry.requests),
        }));
    }

    pub fn record_usage_summary(&self, account_id: &str, summary: serde_json::Value) {
        let now = now_ms();
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let account = ensure_integration(&mut state)
            .accounts
            .entry(account_id.to_string())
            .or_default();
        account.usage_summary = Some(UsageSnapshot {
            fetched_at_ms: now,
            summary,
        });
        self.persist_locked(&state);
    }

    pub fn usage_report(&self, accounts: &[(String, String)]) -> UsageReport {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let current = ensure_integration(&mut state).current.clone();
        let mut entries = Vec::with_capacity(accounts.len());
        let mut totals = UsageTotals::default();
        for (id, label) in accounts {
            let account = state
                .integrations
                .get(INTEGRATION)
                .and_then(|integration| integration.accounts.get(id));
            let usage = account.map(|entry| entry.usage.clone()).unwrap_or_default();
            let models = account.map(|entry| entry.models.clone()).unwrap_or_default();
            let upstream_summary = account.and_then(|entry| entry.usage_summary.clone());
            totals.requests = totals.requests.saturating_add(usage.requests);
            totals.input_tokens = totals.input_tokens.saturating_add(usage.input_tokens);
            totals.output_tokens = totals.output_tokens.saturating_add(usage.output_tokens);
            totals.cache_read_tokens = totals.cache_read_tokens.saturating_add(usage.cache_read_tokens);
            totals.reasoning_tokens = totals.reasoning_tokens.saturating_add(usage.reasoning_tokens);
            totals.updated_at_ms = totals.updated_at_ms.max(usage.updated_at_ms);
            entries.push(UsageEntry {
                id: id.clone(),
                label: label.clone(),
                current: current.as_deref() == Some(id.as_str()),
                usage,
                models,
                upstream_summary,
            });
        }
        UsageReport {
            accounts: entries,
            totals,
        }
    }

    pub fn set_current(&self, account_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        ensure_integration(&mut state).current = Some(account_id.to_string());
        self.persist_locked(&state);
    }

    pub fn disable_account(&self, account_id: &str, reason: &str) {
        let now = now_ms();
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let account = ensure_integration(&mut state)
            .accounts
            .entry(account_id.to_string())
            .or_default();
        account.disabled = true;
        account.disabled_reason = Some(reason.to_string());
        account.disabled_at_ms = Some(now);
        account.cooldown_until_ms = None;
        account.cooldown_reason = None;
        self.persist_locked(&state);
    }

    fn clear_account_faults(account: &mut AccountState) {
        account.disabled = false;
        account.disabled_reason = None;
        account.disabled_at_ms = None;
        account.cooldown_until_ms = None;
        account.cooldown_reason = None;
        account.quota.clear();
        account.blocked_models.clear();
        account.last_status = None;
        account.last_error_type = None;
        account.last_error_message = None;
    }

    pub fn enable_account(&self, account_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let account = ensure_integration(&mut state)
            .accounts
            .entry(account_id.to_string())
            .or_default();
        Self::clear_account_faults(account);
        self.persist_locked(&state);
    }

    pub fn reset_accounts(&self, account_id: Option<&str>) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        {
            let integration = ensure_integration(&mut state);
            match account_id {
                Some(id) => {
                    if let Some(account) = integration.accounts.get_mut(id) {
                        Self::clear_account_faults(account);
                    }
                    integration.sessions.retain(|_, binding| binding.account_id != id);
                }
                None => {
                    for account in integration.accounts.values_mut() {
                        Self::clear_account_faults(account);
                    }
                    integration.sessions.clear();
                }
            }
        }
        self.persist_locked(&state);
    }

    pub fn statuses(&self, accounts: &[(String, String)]) -> Vec<StatusEntry> {
        let now = now_ms();
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let current = ensure_integration(&mut state).current.clone();
        accounts
            .iter()
            .map(|(id, label)| {
                let (healthy, reason, until_ms) = account_health(&mut state, id, "", now);
                let disabled = state
                    .integrations
                    .get(INTEGRATION)
                    .and_then(|integration| integration.accounts.get(id))
                    .map(|account| account.disabled)
                    .unwrap_or(false);
                let mut blocked_models = state
                    .integrations
                    .get(INTEGRATION)
                    .and_then(|integration| integration.accounts.get(id))
                    .map(|account| account.blocked_models.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                blocked_models.sort();
                StatusEntry {
                    id: id.clone(),
                    label: label.clone(),
                    current: current.as_deref() == Some(id.as_str()),
                    healthy,
                    disabled,
                    reason,
                    until_ms,
                    blocked_models,
                }
            })
            .collect()
    }

    pub fn reset_state_and_persist(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        *state = PoolState::default();
        self.usage_dirty.store(false, Ordering::Relaxed);
        self.persist_locked(&state);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        if self.usage_dirty.swap(false, Ordering::Relaxed) {
            let state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
            self.persist_locked(&state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Kind;

    fn make_pool() -> (Pool, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let pool = Pool::new(dir.path().join("state.json"));
        (pool, dir)
    }

    #[test]
    fn sticky_order_drains_and_rotates() {
        let (pool, _dir) = make_pool();
        let accounts = vec!["a".to_string(), "b".to_string()];
        assert_eq!(pool.order_ids(&accounts, "model"), vec!["a", "b"]);
        let now = crate::classify::now_ms();
        let failure = FailureInfo {
            status: 429,
            retry_after_ms: None,
            body: format!(
                "{{\"error\":{{\"rateLimit\":{{\"window\":\"weekly\",\"reset\":{}}}}}}}",
                (now + 3_600_000) / 1000
            ),
            message: Some("usage limit for your plan".to_string()),
        };
        let classification = pool.record_failure("a", "model", &failure).expect("quota");
        assert_eq!(classification.kind, Kind::Quota);
        assert_eq!(pool.order_ids(&accounts, "model"), vec!["b"]);
        pool.record_failure(
            "b",
            "model",
            &FailureInfo {
                status: 403,
                retry_after_ms: None,
                body: "MODEL_NOT_IN_PLAN: x".to_string(),
                message: None,
            },
        );
        assert_eq!(pool.order_ids(&accounts, "model"), vec!["b", "a"]);
    }

    #[test]
    fn state_persists_across_instances() {
        let (pool, dir) = make_pool();
        let accounts = vec!["a".to_string(), "b".to_string()];
        assert_eq!(pool.order_ids(&accounts, "model"), vec!["a", "b"]);
        pool.record_failure(
            "a",
            "model",
            &FailureInfo {
                status: 403,
                retry_after_ms: None,
                body: "MODEL_NOT_IN_PLAN".to_string(),
                message: None,
            },
        );
        drop(pool);
        let reopened = Pool::new(dir.path().join("state.json"));
        assert_eq!(reopened.order_ids(&accounts, "model"), vec!["b"]);
    }

    #[test]
    fn model_plan_blocks_are_scoped_to_one_model() {
        let (pool, _dir) = make_pool();
        let accounts = vec!["a".to_string(), "b".to_string()];
        assert_eq!(pool.order_ids(&accounts, "m1"), vec!["a", "b"]);
        pool.record_failure(
            "a",
            "m1",
            &FailureInfo {
                status: 403,
                retry_after_ms: None,
                body: "{\"error\":{\"code\":\"MODEL_NOT_IN_PLAN\"}}".to_string(),
                message: None,
            },
        );
        assert_eq!(pool.order_ids(&accounts, "m1"), vec!["b"]);
        assert!(pool.order_ids(&accounts, "m2").contains(&"a".to_string()));
        pool.reset_accounts(Some("a"));
        let order = pool.order_ids(&accounts, "m1");
        assert_eq!(order.len(), 2);
    }

    #[test]
    fn session_affinity_starts_from_bound_account() {
        let (pool, _dir) = make_pool();
        let accounts = vec!["a".to_string(), "b".to_string()];
        pool.record_success_with_session("b", Some("session-1"));
        assert_eq!(pool.order_ids_with_session(&accounts, "m", Some("session-1"))[0], "b");
        pool.set_current("a");
        assert_eq!(pool.order_ids_with_session(&accounts, "m", Some("other"))[0], "a");
        assert_eq!(pool.order_ids_with_session(&accounts, "m", Some("session-1"))[0], "b");
    }

    #[test]
    fn usage_batches_and_flushes_on_drop() {
        let (pool, dir) = make_pool();
        let accounts = vec![("a".to_string(), "Account A".to_string())];
        pool.record_usage(
            "a",
            UsageDelta {
                input_tokens: 2,
                output_tokens: 1,
                ..UsageDelta::default()
            },
        );
        let report = pool.usage_report(&accounts);
        assert_eq!(report.totals.requests, 1);
        assert_eq!(report.totals.input_tokens, 2);
        drop(report);
        drop(pool);
        let reopened = Pool::new(dir.path().join("state.json"));
        let report = reopened.usage_report(&accounts);
        assert_eq!(report.totals.requests, 1);
        assert_eq!(report.totals.input_tokens, 2);
        assert_eq!(report.totals.output_tokens, 1);
    }
}
