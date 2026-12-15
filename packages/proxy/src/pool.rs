use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::classify::{classify_failure, now_ms, Classification, FailureInfo, Kind};

const INTEGRATION: &str = "commandcode";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct QuotaState {
    until_ms: u64,
    reason: String,
    updated_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    last_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct IntegrationState {
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<String>,
    accounts: HashMap<String, AccountState>,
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
}

pub struct Pool {
    path: PathBuf,
    state: Mutex<PoolState>,
}

fn ensure_integration<'a>(state: &'a mut PoolState) -> &'a mut IntegrationState {
    state
        .integrations
        .entry(INTEGRATION.to_string())
        .or_default()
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
        return (false, account.disabled_reason.clone().or(Some("disabled".to_string())), None);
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
            path,
            state: Mutex::new(state),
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
        if account_ids.is_empty() {
            return Vec::new();
        }
        let now = now_ms();
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let current = ensure_integration(&mut state).current.clone();
        let sticky = match current {
            Some(ref id) if account_ids.iter().any(|account| account == id) => id.clone(),
            _ => account_ids[0].clone(),
        };
        let start_index = account_ids
            .iter()
            .position(|account| account == &sticky)
            .unwrap_or(0);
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
        let chosen = healthy
            .first()
            .cloned()
            .or_else(|| ordered.first().cloned());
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

    pub fn record_failure(
        &self,
        account_id: &str,
        _model: &str,
        info: &FailureInfo,
    ) -> Option<Classification> {
        let now = now_ms();
        let classification = classify_failure(info, now)?;
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        {
            let integration = ensure_integration(&mut state);
            let account = integration.accounts.entry(account_id.to_string()).or_default();
            account.last_status = if info.status == 0 { None } else { Some(info.status) };
            account.last_error_type = Some(match classification.kind {
                Kind::Disable => "disable".to_string(),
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
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let integration = ensure_integration(&mut state);
        if integration.current.as_deref() != Some(account_id) {
            integration.current = Some(account_id.to_string());
            self.persist_locked(&state);
        }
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
                StatusEntry {
                    id: id.clone(),
                    label: label.clone(),
                    current: current.as_deref() == Some(id.as_str()),
                    healthy,
                    disabled,
                    reason,
                    until_ms,
                }
            })
            .collect()
    }

    pub fn reset_state_and_persist(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        *state = PoolState::default();
        self.persist_locked(&state);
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
}
