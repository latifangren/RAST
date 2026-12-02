//! Auto block (Control Panel → Security → Protection): an address that keeps
//! failing to sign in is turned away from RAST for a while. Administrators
//! also block and allow addresses by hand. Both lists live in `settings`
//! (`security.autoblock.blocked`, `security.autoblock.allow`) and in memory,
//! because [`guard`] looks at every request.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use axum::{
    extract::{Request, State},
    http::{header, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

use super::policy;
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    notifications::{self, NewNotification},
    state::AppState,
};

const BLOCKED_KEY: &str = "security.autoblock.blocked";
const ALLOW_KEY: &str = "security.autoblock.allow";
const MAX_ENTRIES: usize = 5000;
const MAX_NOTE: usize = 120;
const DAY_MS: i64 = 86_400_000;
const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// An address or a network (`203.0.113.7`, `198.51.100.0/24`).
    pub value: String,
    pub added_at: i64,
    /// When the block ends; `None` keeps it.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// `auto` (failed sign-ins) or `manual`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub added_by: Option<String>,
}

impl Entry {
    fn net(&self) -> Option<IpNet> {
        parse_net(&self.value)
    }

    fn live(&self, now: i64) -> bool {
        self.expires_at.is_none_or(|at| at > now)
    }
}

#[derive(Default)]
struct Lists {
    loaded: bool,
    blocked: Vec<(IpNet, Entry)>,
    allow: Vec<(IpNet, Entry)>,
    failures: HashMap<IpAddr, VecDeque<i64>>,
}

fn lists() -> &'static Mutex<Lists> {
    static LISTS: OnceLock<Mutex<Lists>> = OnceLock::new();
    LISTS.get_or_init(|| Mutex::new(Lists::default()))
}

/// `203.0.113.7` → `/32`, `2001:db8::/48` as given; the host part of a
/// network is dropped (`10.1.2.3/8` → `10.0.0.0/8`).
pub fn parse_net(raw: &str) -> Option<IpNet> {
    let raw = raw.trim();
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Some(IpNet::from(ip));
    }
    raw.parse::<IpNet>().ok().map(|net| net.trunc())
}

fn show(net: &IpNet) -> String {
    if net.prefix_len() == net.max_prefix_len() {
        net.addr().to_string()
    } else {
        net.to_string()
    }
}

/// This machine and the Docker/LAN side of it are never turned away.
fn always_allowed(ip: IpAddr) -> bool {
    ip.is_loopback() || ip.is_unspecified()
}

async fn read(pool: &SqlitePool, key: &str) -> Vec<Entry> {
    db::get_setting(pool, key)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Read both lists into memory (at start).
pub async fn load(pool: &SqlitePool) {
    let blocked = read(pool, BLOCKED_KEY).await;
    let allow = read(pool, ALLOW_KEY).await;
    let mut lists = lists().lock().unwrap_or_else(|e| e.into_inner());
    lists.blocked = blocked
        .into_iter()
        .filter_map(|e| e.net().map(|n| (n, e)))
        .collect();
    lists.allow = allow
        .into_iter()
        .filter_map(|e| e.net().map(|n| (n, e)))
        .collect();
    lists.loaded = true;
}

/// Is `ip` turned away? (Cheap: called for every request.)
pub fn is_blocked(ip: IpAddr) -> bool {
    if always_allowed(ip) {
        return false;
    }
    let now = db::now_ms();
    let lists = lists().lock().unwrap_or_else(|e| e.into_inner());
    if lists.blocked.is_empty() {
        return false;
    }
    if lists.allow.iter().any(|(net, _)| net.contains(&ip)) {
        return false;
    }
    lists
        .blocked
        .iter()
        .any(|(net, entry)| entry.live(now) && net.contains(&ip))
}

/// Middleware: answer a blocked address with 403 before anything else runs.
pub async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    if let Some(peer) = peer {
        let ip = crate::auth::client_ip(request.headers(), peer, &state.config);
        if is_blocked(ip) {
            let api = request.uri().path().starts_with("/api/");
            return if api {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": {
                            "code": "blocked",
                            "message": "This address is blocked. An administrator can unblock it in Control Panel → Security → Protection."
                        }
                    })),
                )
                    .into_response()
            } else {
                (
                    StatusCode::FORBIDDEN,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "This address is blocked by the server's administrator.\n",
                )
                    .into_response()
            };
        }
    }
    next.run(request).await
}

async fn save(state: &AppState, key: &str, entries: &[Entry]) -> AppResult<()> {
    let raw = serde_json::to_string(entries).map_err(|e| AppError::Internal(e.to_string()))?;
    db::set_setting(&state.db, key, &raw).await
}

fn snapshot(entries: &[(IpNet, Entry)]) -> Vec<Entry> {
    entries.iter().map(|(_, e)| e.clone()).collect()
}

/// A failed sign-in from `ip`: block it once it failed often enough.
pub async fn failed_sign_in(state: &AppState, ip: IpAddr) {
    let policy = policy::current();
    if !policy.auto_block || always_allowed(ip) {
        return;
    }
    let now = db::now_ms();
    let window = policy.block_window_minutes * 60_000;
    let entry = {
        let mut lists = lists().lock().unwrap_or_else(|e| e.into_inner());
        if lists.allow.iter().any(|(net, _)| net.contains(&ip)) {
            return;
        }
        if lists
            .blocked
            .iter()
            .any(|(net, e)| e.live(now) && net.contains(&ip))
        {
            return;
        }
        // Forget addresses that stopped trying, so the map stays small.
        if lists.failures.len() > 10_000 {
            lists
                .failures
                .retain(|_, times| times.back().is_some_and(|t| now - t < window));
        }
        let times = lists.failures.entry(ip).or_default();
        times.push_back(now);
        while times.front().is_some_and(|t| now - t >= window) {
            times.pop_front();
        }
        if (times.len() as i64) < policy.block_attempts {
            return;
        }
        lists.failures.remove(&ip);
        let entry = Entry {
            value: ip.to_string(),
            added_at: now,
            expires_at: (policy.block_days > 0).then(|| now + policy.block_days * DAY_MS),
            source: "auto".into(),
            note: format!(
                "{} failed sign-ins within {} min",
                policy.block_attempts, policy.block_window_minutes
            ),
            added_by: None,
        };
        lists.blocked.retain(|(net, _)| *net != IpNet::from(ip));
        lists.blocked.push((IpNet::from(ip), entry.clone()));
        if lists.blocked.len() > MAX_ENTRIES {
            let extra = lists.blocked.len() - MAX_ENTRIES;
            lists.blocked.drain(..extra);
        }
        (entry, snapshot(&lists.blocked))
    };
    let (entry, all) = entry;
    if let Err(error) = save(state, BLOCKED_KEY, &all).await {
        tracing::warn!(%error, "keeping the block list failed");
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("security.autoblock.block")
            .ip(&entry.value)
            .object("address", &entry.value)
            .detail(&entry.note)
            .success(),
    )
    .await;
    let admins = notifications::active_admin_ids(&state.db)
        .await
        .unwrap_or_default();
    let until = match policy.block_days {
        0 => "until an administrator unblocks it".to_string(),
        1 => "for a day".to_string(),
        days => format!("for {days} days"),
    };
    let note = NewNotification::new(
        "controlpanel",
        "Control Panel",
        "warning",
        format!("Blocked {}", entry.value),
    )
    .body(format!(
        "{} failed to sign in {} times within {} minutes and is blocked {until}.",
        entry.value, policy.block_attempts, policy.block_window_minutes
    ))
    .action(
        "controlpanel",
        Some(json!({ "tab": "security", "section": "protection" })),
    );
    notifications::create_for_users(&state.db, &state.events, admins, note).await;
    super::changed(state, "protection", json!({ "blocked": entry.value }));
}

pub fn view() -> Value {
    let now = db::now_ms();
    let lists = lists().lock().unwrap_or_else(|e| e.into_inner());
    let mut blocked: Vec<&Entry> = lists
        .blocked
        .iter()
        .map(|(_, e)| e)
        .filter(|e| e.live(now))
        .collect();
    blocked.sort_by_key(|e| std::cmp::Reverse(e.added_at));
    let mut allow: Vec<&Entry> = lists.allow.iter().map(|(_, e)| e).collect();
    allow.sort_by(|a, b| a.value.cmp(&b.value));
    json!({ "blocked": blocked, "allow": allow })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressBody {
    /// `block` or `allow`.
    pub list: String,
    pub value: String,
    #[serde(default)]
    pub note: String,
    /// Days a manual block lasts; 0 or absent keeps it.
    #[serde(default)]
    pub days: Option<i64>,
}

fn which(list: &str) -> AppResult<&'static str> {
    match list {
        "block" | "blocked" => Ok(BLOCKED_KEY),
        "allow" | "allowed" => Ok(ALLOW_KEY),
        _ => Err(AppError::bad_request("list is block or allow")),
    }
}

/// Add an address or network to the block or allow list.
pub async fn add(
    state: &AppState,
    user: &AuthUser,
    client_ip: IpAddr,
    body: AddressBody,
) -> AppResult<Value> {
    let key = which(&body.list)?;
    let net = parse_net(&body.value).ok_or_else(|| {
        AppError::bad_request("give an IP address or a network like 192.168.1.0/24")
    })?;
    let note: String = body.note.trim().chars().take(MAX_NOTE).collect();
    let now = db::now_ms();
    if key == BLOCKED_KEY {
        if net.contains(&client_ip) {
            return Err(AppError::bad_request(
                "this is the address you are signed in from; blocking it would lock you out",
            ));
        }
        if always_allowed(net.addr()) {
            return Err(AppError::bad_request(
                "this machine's own addresses are always allowed",
            ));
        }
        let wide = match net {
            IpNet::V4(n) => n.prefix_len() < 8,
            IpNet::V6(n) => n.prefix_len() < 16,
        };
        if wide {
            return Err(AppError::bad_request("that network is too wide to block"));
        }
    }
    let days = body.days.unwrap_or(0);
    if !(0..=365).contains(&days) {
        return Err(AppError::bad_request("a block lasts 0–365 days"));
    }
    let entry = Entry {
        value: show(&net),
        added_at: now,
        expires_at: (key == BLOCKED_KEY && days > 0).then(|| now + days * DAY_MS),
        source: "manual".into(),
        note,
        added_by: Some(user.username.clone()),
    };
    let all = {
        let mut lists = lists().lock().unwrap_or_else(|e| e.into_inner());
        let target = if key == BLOCKED_KEY {
            &mut lists.blocked
        } else {
            &mut lists.allow
        };
        target.retain(|(n, _)| *n != net);
        target.push((net, entry.clone()));
        if target.len() > MAX_ENTRIES {
            return Err(AppError::bad_request("the list is full"));
        }
        snapshot(target)
    };
    save(state, key, &all).await?;
    let list = if key == BLOCKED_KEY { "block" } else { "allow" };
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(if key == BLOCKED_KEY {
            "security.autoblock.block"
        } else {
            "security.autoblock.allow"
        })
        .actor(user)
        .ip(client_ip.to_string())
        .object("address", &entry.value)
        .detail(format!("added to the {list} list"))
        .success(),
    )
    .await;
    super::changed(state, "protection", json!({ list: entry.value }));
    Ok(view())
}

/// Take an address or network off the block or allow list.
pub async fn remove(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    list: &str,
    value: &str,
) -> AppResult<Value> {
    let key = which(list)?;
    let net = parse_net(value).ok_or_else(|| AppError::bad_request("unknown address"))?;
    let all = {
        let mut lists = lists().lock().unwrap_or_else(|e| e.into_inner());
        let target = if key == BLOCKED_KEY {
            &mut lists.blocked
        } else {
            &mut lists.allow
        };
        let before = target.len();
        target.retain(|(n, _)| *n != net);
        if target.len() == before {
            return Err(AppError::NotFound("that address is not on the list"));
        }
        snapshot(target)
    };
    save(state, key, &all).await?;
    let list = if key == BLOCKED_KEY { "block" } else { "allow" };
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(if key == BLOCKED_KEY {
            "security.autoblock.unblock"
        } else {
            "security.autoblock.disallow"
        })
        .actor(user)
        .ip(client_ip)
        .object("address", show(&net))
        .detail(format!("removed from the {list} list"))
        .success(),
    )
    .await;
    super::changed(state, "protection", json!({ "removed": show(&net) }));
    Ok(view())
}

/// Drop blocks that ran out, now and then.
pub fn spawn_sweep(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SWEEP_EVERY).await;
            let now = db::now_ms();
            let changed = {
                let mut lists = lists().lock().unwrap_or_else(|e| e.into_inner());
                let before = lists.blocked.len();
                lists.blocked.retain(|(_, e)| e.live(now));
                (lists.blocked.len() != before).then(|| snapshot(&lists.blocked))
            };
            if let Some(all) = changed {
                if let Err(error) = save(&state, BLOCKED_KEY, &all).await {
                    tracing::warn!(%error, "keeping the block list failed");
                }
                super::changed(&state, "protection", json!({ "expired": true }));
            }
        }
    });
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    let mut lists = lists().lock().unwrap_or_else(|e| e.into_inner());
    *lists = Lists::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_networks_are_read() {
        assert_eq!(show(&parse_net("203.0.113.7").unwrap()), "203.0.113.7");
        assert_eq!(show(&parse_net(" 10.1.2.3/8 ").unwrap()), "10.0.0.0/8");
        assert_eq!(show(&parse_net("2001:db8::1/48").unwrap()), "2001:db8::/48");
        assert!(parse_net("example.com").is_none());
        assert!(parse_net("10.0.0.0/33").is_none());
    }

    #[tokio::test]
    async fn failed_sign_ins_block_an_address() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::security::certs::tests::test_state(dir.path()).await;
        reset_for_tests();
        let admin = AuthUser {
            id: 7,
            username: "boss".into(),
            display_name: "Boss".into(),
            role: crate::auth::Role::Admin,
            session_id: "s".into(),
            quota_bytes: 0,
            must_change_password: false,
        };
        let me: IpAddr = "198.51.100.9".parse().unwrap();
        let bad: IpAddr = "203.0.113.77".parse().unwrap();
        let friend: IpAddr = "203.0.113.78".parse().unwrap();
        policy::update(
            &state,
            &admin,
            "198.51.100.9",
            policy::PolicyPatch {
                auto_block: Some(true),
                block_attempts: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        for _ in 0..2 {
            failed_sign_in(&state, bad).await;
        }
        assert!(!is_blocked(bad));
        failed_sign_in(&state, bad).await;
        assert!(is_blocked(bad));
        // Loopback is never blocked; the allow list wins.
        for _ in 0..5 {
            failed_sign_in(&state, "127.0.0.1".parse().unwrap()).await;
        }
        assert!(!is_blocked("127.0.0.1".parse().unwrap()));
        add(
            &state,
            &admin,
            me,
            AddressBody {
                list: "allow".into(),
                value: "203.0.113.78".into(),
                note: String::new(),
                days: None,
            },
        )
        .await
        .unwrap();
        for _ in 0..5 {
            failed_sign_in(&state, friend).await;
        }
        assert!(!is_blocked(friend));
        // An administrator cannot block their own address.
        let own = add(
            &state,
            &admin,
            me,
            AddressBody {
                list: "block".into(),
                value: "198.51.100.0/24".into(),
                note: String::new(),
                days: None,
            },
        )
        .await;
        assert!(own.is_err());
        // The lists survive a restart.
        reset_for_tests();
        load(&state.db).await;
        assert!(is_blocked(bad));
        remove(&state, &admin, "198.51.100.9", "block", "203.0.113.77")
            .await
            .unwrap();
        assert!(!is_blocked(bad));
        let titles: Vec<String> = notifications::list(&state.db, 7, 10, false)
            .await
            .unwrap()
            .0
            .into_iter()
            .map(|n| n.title)
            .collect();
        assert_eq!(titles, vec!["Blocked 203.0.113.77"]);
        policy::update(
            &state,
            &admin,
            "198.51.100.9",
            policy::PolicyPatch {
                auto_block: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    #[test]
    fn entries_run_out() {
        let entry = Entry {
            value: "203.0.113.7".into(),
            added_at: 0,
            expires_at: Some(100),
            source: "auto".into(),
            note: String::new(),
            added_by: None,
        };
        assert!(entry.live(99));
        assert!(!entry.live(100));
        let keep = Entry {
            expires_at: None,
            ..entry
        };
        assert!(keep.live(i64::MAX));
    }
}
