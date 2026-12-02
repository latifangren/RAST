//! Security settings an administrator changes in Control Panel → Security:
//! idle sign-out, sessions on restart, account lockout, auto block and the
//! firewall notifications. One JSON value in `settings` (`security.policy`),
//! kept in memory as well because sign-ins and every request read it.

use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::{
    audit::{self, AuditLog},
    auth::{totp, AuthUser},
    db,
    error::{AppError, AppResult},
    state::AppState,
};

pub const KEY: &str = "security.policy";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Policy {
    /// Sign a browser out after this many minutes without input; 0 = never.
    pub idle_logout_minutes: i64,
    /// Sign every account out when RAST starts.
    pub clear_sessions_on_start: bool,
    /// Lock an account name from an address after `lockout_attempts` wrong
    /// passwords in a row from there (`auth::lockout`).
    pub lockout_enabled: bool,
    pub lockout_attempts: i64,
    pub lockout_minutes: i64,
    /// Block an address after `block_attempts` failed sign-ins within
    /// `block_window_minutes`.
    pub auto_block: bool,
    pub block_attempts: i64,
    pub block_window_minutes: i64,
    /// Lift an automatic block after this many days; 0 = keep it.
    pub block_days: i64,
    /// Tell administrators when the firewall or fail2ban stops or starts.
    pub firewall_notify: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            idle_logout_minutes: 0,
            clear_sessions_on_start: false,
            lockout_enabled: true,
            lockout_attempts: 5,
            lockout_minutes: 15,
            auto_block: false,
            block_attempts: 10,
            block_window_minutes: 5,
            block_days: 1,
            firewall_notify: true,
        }
    }
}

impl Policy {
    fn check(&self) -> Result<(), &'static str> {
        if !(0..=1440).contains(&self.idle_logout_minutes) {
            return Err("the logout timer is 0–1440 minutes");
        }
        if !(3..=50).contains(&self.lockout_attempts) {
            return Err("an account locks after 3–50 failed sign-ins");
        }
        if !(1..=1440).contains(&self.lockout_minutes) {
            return Err("an account stays locked 1–1440 minutes");
        }
        if !(3..=100).contains(&self.block_attempts) {
            return Err("an address is blocked after 3–100 failed sign-ins");
        }
        if !(1..=1440).contains(&self.block_window_minutes) {
            return Err("failed sign-ins count within 1–1440 minutes");
        }
        if !(0..=365).contains(&self.block_days) {
            return Err("a block lasts 0–365 days");
        }
        Ok(())
    }
}

fn cell() -> &'static RwLock<Policy> {
    static CELL: OnceLock<RwLock<Policy>> = OnceLock::new();
    CELL.get_or_init(|| RwLock::new(Policy::default()))
}

/// The policy in force (as last loaded or saved).
pub fn current() -> Policy {
    cell().read().map(|p| p.clone()).unwrap_or_default()
}

fn adopt(policy: Policy) {
    if let Ok(mut slot) = cell().write() {
        *slot = policy;
    }
}

/// Read the saved policy into memory (at start).
pub async fn load(pool: &SqlitePool) -> Policy {
    let policy: Policy = db::get_setting(pool, KEY)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    adopt(policy.clone());
    policy
}

/// Sign everybody out when the policy asks for it (RAST is starting).
pub async fn clear_sessions_if_asked(pool: &SqlitePool) {
    if !current().clear_sessions_on_start {
        return;
    }
    match sqlx::query("UPDATE sessions SET revoked_at = ? WHERE revoked_at IS NULL")
        .bind(db::now_ms())
        .execute(pool)
        .await
    {
        Ok(done) => tracing::info!(
            sessions = done.rows_affected(),
            "signed every session out (Security → sign everyone out when RAST starts)"
        ),
        Err(error) => tracing::warn!(%error, "signing sessions out at start failed"),
    }
}

/// A change from Control Panel → Security; absent fields keep their value.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyPatch {
    pub idle_logout_minutes: Option<i64>,
    pub clear_sessions_on_start: Option<bool>,
    pub lockout_enabled: Option<bool>,
    pub lockout_attempts: Option<i64>,
    pub lockout_minutes: Option<i64>,
    pub auto_block: Option<bool>,
    pub block_attempts: Option<i64>,
    pub block_window_minutes: Option<i64>,
    pub block_days: Option<i64>,
    pub firewall_notify: Option<bool>,
    /// `off`, `admins` or `all` (kept where Settings kept it).
    pub require_two_factor: Option<String>,
}

pub async fn update(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    patch: PolicyPatch,
) -> AppResult<Value> {
    let before = current();
    let mut next = before.clone();
    macro_rules! take {
        ($($field:ident),*) => {$(
            if let Some(value) = patch.$field {
                next.$field = value;
            }
        )*};
    }
    take!(
        idle_logout_minutes,
        clear_sessions_on_start,
        lockout_enabled,
        lockout_attempts,
        lockout_minutes,
        auto_block,
        block_attempts,
        block_window_minutes,
        block_days,
        firewall_notify
    );
    next.check().map_err(AppError::bad_request)?;

    let mut changed: Vec<&str> = Vec::new();
    if let Some(raw) = patch.require_two_factor.as_deref() {
        let wanted = totp::TwoFactorPolicy::parse(raw).ok_or_else(|| {
            AppError::bad_request("requireTwoFactor must be one of: off, admins, all")
        })?;
        if wanted != totp::enforcement_policy(&state.db).await {
            if wanted.applies_to(user.role) && !totp::is_enabled(&state.db, user.id).await? {
                return Err(AppError::bad_request(
                    "turn on 2-factor authentication for your own account first (Profile → Security)",
                ));
            }
            db::set_setting(
                &state.db,
                totp::TwoFactorPolicy::SETTING_KEY,
                wanted.as_str(),
            )
            .await?;
            changed.push("requireTwoFactor");
            state
                .events
                .publish_admin("settings.changed", json!({ "keys": ["requireTwoFactor"] }));
        }
    }

    if next != before {
        let raw = serde_json::to_string(&next).map_err(|e| AppError::Internal(e.to_string()))?;
        db::set_setting(&state.db, KEY, &raw).await?;
        adopt(next.clone());
        let a = serde_json::to_value(&before).unwrap_or(Value::Null);
        let b = serde_json::to_value(&next).unwrap_or(Value::Null);
        if let (Value::Object(a), Value::Object(b)) = (a, b) {
            for (key, value) in &b {
                if a.get(key) != Some(value) {
                    changed.push(match key.as_str() {
                        "idleLogoutMinutes" => "idleLogoutMinutes",
                        "clearSessionsOnStart" => "clearSessionsOnStart",
                        "lockoutEnabled" => "lockoutEnabled",
                        "lockoutAttempts" => "lockoutAttempts",
                        "lockoutMinutes" => "lockoutMinutes",
                        "autoBlock" => "autoBlock",
                        "blockAttempts" => "blockAttempts",
                        "blockWindowMinutes" => "blockWindowMinutes",
                        "blockDays" => "blockDays",
                        _ => "firewallNotify",
                    });
                }
            }
        }
        if before.idle_logout_minutes != next.idle_logout_minutes {
            // Every open desktop learns the new logout timer.
            state.events.publish(
                "security.idle",
                json!({ "idleLogoutMinutes": next.idle_logout_minutes }),
            );
        }
    }
    if !changed.is_empty() {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("security.policy.update")
                .actor(user)
                .ip(client_ip)
                .object("settings", "security")
                .detail(changed.join(", "))
                .success(),
        )
        .await;
        super::changed(state, "policy", json!({ "keys": changed }));
    }
    Ok(view(state).await)
}

// ---------------------------------------------------------------------------
// What the Security, Account and Advanced tabs show
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CpuIssue {
    pub name: String,
    pub status: String,
    /// `ok` (not affected / mitigated), `warn` (partly) or `error` (vulnerable).
    pub tone: &'static str,
}

/// `/sys/devices/system/cpu/vulnerabilities/*`: the kernel's view of
/// Spectre, Meltdown and their relatives.
pub fn cpu_issues(dir: &std::path::Path) -> Vec<CpuIssue> {
    let mut out: Vec<CpuIssue> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let status = std::fs::read_to_string(entry.path()).ok()?;
                    let status = status.trim().to_string();
                    let lower = status.to_ascii_lowercase();
                    let tone = if lower.starts_with("not affected") {
                        "ok"
                    } else if lower.starts_with("vulnerable") {
                        "error"
                    } else if lower.contains("vulnerable") || lower.starts_with("unknown") {
                        "warn"
                    } else {
                        "ok"
                    };
                    Some(CpuIssue { name, status, tone })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// `mitigations=` from the kernel command line (`auto` when absent).
pub fn kernel_mitigations(cmdline: &str) -> String {
    cmdline
        .split_whitespace()
        .find_map(|word| word.strip_prefix("mitigations="))
        .unwrap_or("auto")
        .to_string()
}

pub async fn view(state: &AppState) -> Value {
    let policy = current();
    let cfg = &state.config;
    let two_factor = totp::enforcement_policy(&state.db).await;
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    json!({
        "policy": policy,
        "requireTwoFactor": two_factor.as_str(),
        "sessionTtlHours": cfg.session_ttl_hours,
        "secureCookies": cfg.secure_cookies,
        "publicUrl": cfg.public_url,
        "trustedProxies": cfg.trusted_proxies.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
        "trustForwardedHeaders": cfg.trust_forwarded_headers,
        "cpu": cpu_issues(std::path::Path::new("/sys/devices/system/cpu/vulnerabilities")),
        "kernelMitigations": kernel_mitigations(&cmdline),
        // The CPU maker's microcode (a server component Advanced installs).
        "microcode": crate::packages::components::microcode().map(|id| json!({
            "component": id,
            "installed": crate::packages::components::installed(id),
            "jobId": crate::packages::components::running_job(id),
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_checked() {
        assert!(Policy::default().check().is_ok());
        let bad = Policy {
            lockout_attempts: 2,
            ..Policy::default()
        };
        assert!(bad.check().is_err());
        let bad = Policy {
            idle_logout_minutes: 2000,
            ..Policy::default()
        };
        assert!(bad.check().is_err());
        let bad = Policy {
            block_days: 400,
            ..Policy::default()
        };
        assert!(bad.check().is_err());
    }

    #[test]
    fn older_values_fill_in_defaults() {
        let policy: Policy = serde_json::from_str(r#"{"idleLogoutMinutes":15}"#).unwrap();
        assert_eq!(policy.idle_logout_minutes, 15);
        assert_eq!(policy.lockout_attempts, 5);
        assert!(policy.firewall_notify);
    }

    #[test]
    fn reads_cpu_issues() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("meltdown"), "Not affected\n").unwrap();
        std::fs::write(
            dir.path().join("spectre_v2"),
            "Mitigation: Enhanced / Automatic IBRS; IBPB: conditional\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mds"),
            "Vulnerable: Clear CPU buffers attempted, no microcode\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mmio"),
            "Mitigation: Clear CPU buffers; SMT vulnerable\n",
        )
        .unwrap();
        let issues = cpu_issues(dir.path());
        let tones: Vec<(&str, &str)> = issues.iter().map(|i| (i.name.as_str(), i.tone)).collect();
        assert_eq!(
            tones,
            vec![
                ("mds", "error"),
                ("meltdown", "ok"),
                ("mmio", "warn"),
                ("spectre_v2", "ok")
            ]
        );
        assert_eq!(
            kernel_mitigations("BOOT_IMAGE=/vmlinuz ro mitigations=off quiet"),
            "off"
        );
        assert_eq!(kernel_mitigations("ro quiet"), "auto");
    }
}
