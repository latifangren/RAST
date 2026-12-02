//! The host API: what an app's server may ask RAST for, over its own
//! `host.sock` (0600 in a 0700 folder), each request carrying
//! `Authorization: Bearer <RAST_APP_TOKEN>`. Routes are under `/v1/…`;
//! `hostApi` in `/v1/info` says which (2 adds the rows marked *2*, 3 those
//! marked *3*, 4 those marked *4*, 5 those marked *5*, 6 those marked *6*, 7 those
//! marked *7*, 8 those marked *8*):
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | GET | `/v1/info` | `{hostApi, rastVersion, appId, version, dataDir, publicUrl, localUrl, dockerEnabled, homesRoot, privatePaths}` (`privatePaths`: RAST's data, storage and settings folders, for an app to keep out of what it shows or runs; `localUrl` *2*: RAST's own address on this server, such as `http://127.0.0.1:8720`) |
//! | GET | `/v1/users` | `{users:[{id, username, displayName, role, active, quotaBytes, groups:[id]}]}` |
//! | GET | `/v1/users/{id}` | `{user}` (404 when gone) |
//! | GET | `/v1/groups` | `{groups:[{id, name, workspace}]}` (`workspace` *7*: the group's shared workspace folder, like `/shared/DEVELOPER`, or null: see `docs/APP-PACKAGES.md`) |
//! | GET | `/v1/users/{id}/apps/{appId}` | `{allowed, readOnly, installed, web}`: may the account open that RAST app; `web` *2*: when allowed and its window is a web page, the page's path on `localUrl` (`/api/appweb/{key}/{page}?control`, served by the key alone, with RAST's scripts in the page; `?control` turns on the page command API of the Craft apps that wait for it) |
//! | GET | `/v1/users/{id}/apps` | `{apps:[{id, name, description, opens, commands, window}]}`: the apps the account may open now (built in and installed), in the desktop's order; `opens` as in an app window's manifest; `commands`: its window may answer other apps' requests (a web page window: one that follows the Craft web host contract does); `window` *3*: `web` (a web page window) or `desktop` (RAST's own window code) |
//! | POST | `/v1/users/{id}/window-sessions` | *3*, bound since *8*: `{app}` → `{cookie, token, sessionId, expiresAt, app}`: a session for the account's window of `app` on the server. *8*: `app` is required (400 without it) and is one of `files`, `mail`, `monitor`, `logs` that the account may open now; Control Panel, Terminal, Sandbox Studio, Backup, App Center and Docker are refused (403); the account must have allowed the calling app to open that app's windows (Control Panel → Profile; otherwise 403 with code `consent_required`). The session reaches only that app's routes plus `GET /api/auth/me`, `/api/events` (that app's events only), `/api/appearance` and `/api/appfiles`, signs in requests from this server only, lasts 12 hours from its start (never extended), and ends when the consent, the account's role or its access to the app changes (the account's Sessions list shows it as "RAST app window on the server", and the audit log as `auth.window_session`); with the cookie `cookie=token` on `localUrl`, `/?window=<app>` shows that app's window alone (`window.__rastWindow`: `open(params)`, `request(method, params)`, `answers()`, `state()`, `text()`) |
//! | DELETE | `/v1/users/{id}/window-sessions/{sessionId}` | *3* `{closed}`: ends such a session |
//! | POST | `/v1/events` | `{kind, scope, data}` or `{events:[{kind, scope, data}, …]}` (published in order) → `{delivered}`; each `kind` starts with the app's `eventPrefix`; `scope` is `{to:"all"\|"admins"}`, `{to:"user", userId}`, `{to:"userAndAdmins", userId}` or `{to:"users", userIds}` |
//! | POST | `/v1/audit` | `{action, userId?, username?, objectType?, objectId?, objectPath?, result?, detail?, ip?}`; `action` starts with the app's `eventPrefix` |
//! | GET | `/v1/terminal/status` | the root helper's status, or 503 `terminal_off` |
//! | POST | `/v1/terminal/run` | `{userId, command, timeoutSecs, runId?}` → `RunOutput` (`{exitCode, stdout, stderr, truncated, timedOut}`): one command as root through the terminal helper; 503 `terminal_off`, 409 `refused` (`detail`: the helper's code). With `runId` *4* (1-64 letters, digits, `-`, `_`) the helper keeps its answer for an hour, and the command runs to its end when this request breaks (RAST restarting). `env` *6* (`{NAME: value}`, at most 32 names of letters, digits and `_`, 16 KiB in all): variables the command gets besides its login shell's own, kept out of its text (`ps` shows that to everyone); a helper from before runs it without them and the answer says `envDropped: true` |
//! | POST | `/v1/terminal/run-result` | *4* `{userId, runId, waitSecs}` → `{state: "done", …RunOutput}` once that command ended (waiting up to `waitSecs`, at most 600), or `{state: "running"}`; 409 `refused` with `detail` `unknown_run` when no such command ran in the last hour (or the helper started again since) |
//! | GET | `/v1/sandbox/{userId}` | `{allowed}`: whether the account has a Terminal sandbox |
//! | POST | `/v1/sandbox/run` | `{userId, command, timeoutSecs, runId?}` → `RunOutput`, in the account's sandbox (its home made ready first; `runId` *4* as for `/v1/terminal/run`; 400 with an `env`) |
//! | POST | `/v1/sandbox/run-result` | *4* as `/v1/terminal/run-result`, for the account's sandbox |
//! | POST | `/v1/files/list` | `{userId, path}` → File Station's listing (first 500 by name) |
//! | POST | `/v1/files/read` | `{userId, path, maxBytes}` → `{encoding, content, truncated, …}` |
//! | POST | `/v1/files/search` | `{userId, path, query}` → `{items, total, truncated, …}` (first 100) |
//! | POST | `/v1/files/write` | `{userId, path, content}` → `{entry, existed}`; File Station's checks and quota, and live updates for open windows |
//! | POST | `/v1/files/mkdir` | `{userId, path}` → `{entry}` |
//! | POST | `/v1/files/bytes` | *2* `{userId, path}` → the file's bytes (`application/octet-stream`, at most 64 MiB; 413 past that) |
//! | PUT | `/v1/files/bytes?userId=&path=` | *2* the file's new bytes (at most 64 MiB) → `{entry, existed}`, as `/v1/files/write` |
//! | GET, POST, DELETE | `/v1/users/{id}/webstorage/{appId}/…` | *2* the account's storage of a web page app it may open, as the account's own `/api/webstorage/{appId}/…` (see `api::webstorage`) |
//! | GET, POST | `/v1/migrate/ai…` | RAST AI only: its data from RAST, once (see [`super::migrate`]) |
//!
//! File and command routes act as the account `userId`, with its rights.
//!
//! Later versions add routes; a route of a version never changes meaning.

use std::{os::unix::fs::PermissionsExt, sync::Arc};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderValue},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use tokio::{net::UnixListener, sync::watch, task::JoinHandle};

use super::App;
use crate::{
    access,
    audit::{self, AuditLog},
    auth::{AuthUser, Role},
    error::{AppError, AppResult},
    events::EventScope,
    state::AppState,
};

/// Listen on the app's `host.sock` until the app stops.
pub async fn serve(
    state: AppState,
    app: Arc<App>,
    mut stop: watch::Receiver<bool>,
) -> std::io::Result<JoinHandle<()>> {
    let path = app.host_socket();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let router = routes()
        .layer(middleware::from_fn(require_token))
        .layer(Extension(app))
        .with_state(state);
    Ok(tokio::spawn(async move {
        let shutdown = async move {
            let _ = stop.wait_for(|stopped| *stopped).await;
        };
        if let Err(error) = axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await
        {
            tracing::warn!(%error, "app host API stopped");
        }
    }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/info", get(info))
        .route("/v1/users", get(users))
        .route("/v1/users/{id}", get(user))
        .route("/v1/users/{id}/apps/{app_id}", get(user_app))
        .route("/v1/users/{id}/apps", get(user_apps))
        .route("/v1/users/{id}/window-sessions", post(window_session_open))
        .route(
            "/v1/users/{id}/window-sessions/{session_id}",
            axum::routing::delete(window_session_close),
        )
        .route("/v1/groups", get(groups))
        .route("/v1/events", post(events))
        .route("/v1/notifications", post(notifications_push))
        .route("/v1/audit", post(audit_entry))
        .route("/v1/terminal/status", get(terminal_status))
        .route("/v1/terminal/run", post(terminal_run))
        .route("/v1/terminal/run-result", post(terminal_run_result))
        .route("/v1/sandbox/{user_id}", get(sandbox_allowed))
        .route("/v1/sandbox/run", post(sandbox_run))
        .route("/v1/sandbox/run-result", post(sandbox_run_result))
        .route("/v1/files/list", post(files_list))
        .route("/v1/files/read", post(files_read))
        .route("/v1/files/search", post(files_search))
        .route(
            "/v1/files/write",
            post(files_write).layer(DefaultBodyLimit::max(2 * MAX_WRITE_BYTES + 64 * 1024)),
        )
        .route("/v1/files/mkdir", post(files_mkdir))
        .route(
            "/v1/files/bytes",
            post(files_bytes)
                .put(files_put_bytes)
                .layer(DefaultBodyLimit::max(MAX_BYTES + 64 * 1024)),
        )
        .merge(crate::api::webstorage::host_routes())
        .route("/v1/migrate/ai", get(super::migrate::dump))
        .route("/v1/migrate/ai/decrypt", post(super::migrate::decrypt))
        .route("/v1/migrate/ai/done", post(super::migrate::done))
}

async fn require_token(request: Request, next: Next) -> Response {
    let Some(app) = request.extensions().get::<Arc<App>>().cloned() else {
        return AppError::Unauthorized("no app").into_response();
    };
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !constant_time_eq(given.as_bytes(), app.token.as_bytes()) {
        return AppError::Unauthorized("the app token is missing or wrong").into_response();
    }
    next.run(request).await
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn info(State(state): State<AppState>, Extension(app): Extension<Arc<App>>) -> Json<Value> {
    let config = &state.config;
    Json(json!({
        "hostApi": 8,
        "rastVersion": crate::VERSION,
        "appId": app.app_id,
        "version": app.version,
        "dataDir": app.data_dir(),
        "publicUrl": config.public_url,
        "localUrl": local_url(config.bind),
        "dockerEnabled": config.docker_enabled,
        "homesRoot": state.storage.homes_root,
        "privatePaths": private_paths(config),
    }))
}

/// RAST's own address on this server: where it listens (its loopback
/// address when it listens on every address).
pub fn local_url(bind: std::net::SocketAddr) -> String {
    let ip = match bind.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    format!("http://{}", std::net::SocketAddr::new(ip, bind.port()))
}

/// Places on the server an app must keep out of what it shows or runs:
/// RAST's data and storage folders and its settings folder (real paths too).
pub fn private_paths(config: &crate::config::Config) -> Vec<std::path::PathBuf> {
    let mut out = vec![config.data_dir.clone(), config.storage_dir.clone()];
    if let Some(dir) = config
        .loaded_from
        .as_deref()
        .and_then(std::path::Path::parent)
    {
        if dir != std::path::Path::new("/") {
            out.push(dir.to_path_buf());
        }
    }
    for path in [&config.data_dir, &config.storage_dir] {
        if let Ok(real) = std::fs::canonicalize(path) {
            out.push(real);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn user_json(row: &sqlx::sqlite::SqliteRow, groups: Vec<i64>) -> Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "username": row.get::<String, _>("username"),
        "displayName": row.get::<String, _>("display_name"),
        "role": row.get::<String, _>("role"),
        "active": row.get::<i64, _>("active") != 0,
        "quotaBytes": row.get::<i64, _>("quota_bytes"),
        "groups": groups,
    })
}

async fn memberships(state: &AppState) -> AppResult<Vec<(i64, i64)>> {
    Ok(
        sqlx::query_as::<_, (i64, i64)>("SELECT user_id, group_id FROM group_members")
            .fetch_all(&state.db)
            .await?,
    )
}

async fn users(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT id, username, display_name, role, active, quota_bytes FROM users
         ORDER BY username COLLATE NOCASE",
    )
    .fetch_all(&state.db)
    .await?;
    let members = memberships(&state).await?;
    let users: Vec<Value> = rows
        .iter()
        .map(|row| {
            let id: i64 = row.get("id");
            let groups = members
                .iter()
                .filter(|(user, _)| *user == id)
                .map(|(_, group)| *group)
                .collect();
            user_json(row, groups)
        })
        .collect();
    Ok(Json(json!({ "users": users })))
}

async fn load_user(state: &AppState, id: i64) -> AppResult<sqlx::sqlite::SqliteRow> {
    sqlx::query(
        "SELECT id, username, display_name, role, active, quota_bytes FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound("user not found"))
}

async fn user(State(state): State<AppState>, Path(id): Path<i64>) -> AppResult<Json<Value>> {
    let row = load_user(&state, id).await?;
    let groups = memberships(&state)
        .await?
        .into_iter()
        .filter(|(user, _)| *user == id)
        .map(|(_, group)| group)
        .collect();
    Ok(Json(json!({ "user": user_json(&row, groups) })))
}

async fn groups(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let rows = sqlx::query_as::<_, (i64, String, Option<String>)>(
        "SELECT g.id, g.name, (SELECT s.name FROM shares s WHERE s.id = g.workspace_share_id)
         FROM groups g ORDER BY g.name COLLATE NOCASE",
    )
    .fetch_all(&state.db)
    .await?;
    let groups: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, share)| {
            let workspace = share.map(|share| format!("/shared/{share}"));
            json!({"id": id, "name": name, "workspace": workspace})
        })
        .collect();
    Ok(Json(json!({ "groups": groups })))
}

/// The account, as RAST's own checks see it (active accounts only).
pub async fn acting_user(state: &AppState, id: i64) -> AppResult<AuthUser> {
    let row = load_user(state, id).await?;
    if row.get::<i64, _>("active") == 0 {
        return Err(AppError::Forbidden("this account is turned off"));
    }
    Ok(AuthUser {
        id,
        username: row.get("username"),
        display_name: row.get("display_name"),
        role: Role::parse(&row.get::<String, _>("role")).unwrap_or(Role::User),
        session_id: String::new(),
        quota_bytes: row.get("quota_bytes"),
        must_change_password: false,
    })
}

/// The account behind a host API call (no session of its own).
fn host_user(id: i64, row: &sqlx::sqlite::SqliteRow) -> AuthUser {
    AuthUser {
        id,
        username: row.get("username"),
        display_name: row.get("display_name"),
        role: Role::parse(&row.get::<String, _>("role")).unwrap_or(Role::User),
        session_id: String::new(),
        quota_bytes: row.get("quota_bytes"),
        must_change_password: false,
    }
}

async fn user_apps(State(state): State<AppState>, Path(id): Path<i64>) -> AppResult<Json<Value>> {
    let row = load_user(&state, id).await?;
    let user = host_user(id, &row);
    let mut apps = Vec::new();
    if row.get::<i64, _>("active") != 0 {
        for app_id in access::app_ids() {
            if !access::app_installed(&state.db, &app_id).await {
                continue;
            }
            let window = state.apps.get(&app_id).map(|app| app.spec.window.clone());
            if window.as_ref().is_some_and(|w| w.admin_only) && !user.is_admin() {
                continue;
            }
            if !user.is_admin() && !access::app_access(&state.db, &user, &app_id).await?.allowed {
                continue;
            }
            // A web page window may answer other apps' requests (an app
            // that follows the Craft web host contract does).
            let commands = window.as_ref().is_some_and(|w| w.is_web());
            apps.push(json!({
                "id": app_id,
                "name": access::app_label(&app_id),
                "description": access::app_description(&app_id),
                "opens": window.map(|w| w.opens).unwrap_or_default(),
                "commands": commands,
                "window": if commands { "web" } else { "desktop" },
            }));
        }
    }
    Ok(Json(json!({ "apps": apps })))
}

async fn user_app(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
) -> AppResult<Json<Value>> {
    let row = load_user(&state, id).await?;
    let user = host_user(id, &row);
    let installed = access::app_installed(&state.db, &app_id).await;
    let active = row.get::<i64, _>("active") != 0;
    if !active || !installed {
        return Ok(Json(
            json!({"allowed": false, "readOnly": false, "installed": installed}),
        ));
    }
    let (allowed, read_only) = if user.is_admin() {
        (true, false)
    } else {
        let grant = access::app_access(&state.db, &user, &app_id).await?;
        (grant.allowed, grant.read_only)
    };
    // A web page window's page, for an account that may open it.
    let mut web = None;
    if allowed {
        if let Some(app) = state.apps.get(&app_id) {
            if super::proxy::may_open(&state, &user, &app).await? {
                web = super::proxy::web_page(&state, &app);
            }
        }
    }
    Ok(Json(json!({
        "allowed": allowed,
        "readOnly": read_only,
        "installed": true,
        "web": web,
    })))
}

fn event_prefix(app: &App) -> AppResult<&str> {
    app.spec
        .server
        .as_ref()
        .map(|s| s.event_prefix.as_str())
        .ok_or(AppError::Forbidden("this app has no server"))
}

#[derive(Deserialize)]
#[serde(rename_all_fields = "camelCase", tag = "to")]
enum Scope {
    #[serde(rename = "all")]
    All,
    #[serde(rename = "admins")]
    Admins,
    #[serde(rename = "user")]
    User { user_id: i64 },
    #[serde(rename = "userAndAdmins")]
    UserAndAdmins { user_id: i64 },
    #[serde(rename = "users")]
    Users { user_ids: Vec<i64> },
}

#[derive(Deserialize)]
struct EventBody {
    kind: String,
    scope: Scope,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Events {
    Many { events: Vec<EventBody> },
    One(EventBody),
}

async fn events(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<Events>,
) -> AppResult<Json<Value>> {
    let prefix = event_prefix(&app)?;
    let list = match body {
        Events::Many { events } => events,
        Events::One(one) => vec![one],
    };
    if let Some(bad) = list
        .iter()
        .find(|e| !e.kind.starts_with(prefix) || e.kind.len() > 64)
    {
        return Err(AppError::bad_request(format!(
            "event kinds of this app start with {prefix:?} (not {:?})",
            bad.kind
        )));
    }
    let mut delivered = 0;
    for body in list {
        let scope = match body.scope {
            Scope::All => EventScope::Broadcast,
            Scope::Admins => EventScope::Admin,
            Scope::User { user_id } => EventScope::User(user_id),
            Scope::UserAndAdmins { user_id } => EventScope::UserAndAdmin(user_id),
            Scope::Users { user_ids } => EventScope::Users(user_ids),
        };
        delivered += state.events.publish_scoped(&body.kind, scope, body.data);
    }
    Ok(Json(json!({ "delivered": delivered })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AuditBody {
    action: String,
    user_id: Option<i64>,
    username: String,
    object_type: String,
    object_id: String,
    object_path: String,
    result: String,
    detail: String,
    ip: String,
}

async fn audit_entry(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<AuditBody>,
) -> AppResult<Json<Value>> {
    let prefix = event_prefix(&app)?;
    if !body.action.starts_with(prefix) || body.action.len() > 64 {
        return Err(AppError::bad_request(format!(
            "audit actions of this app start with {prefix:?}"
        )));
    }
    let mut log = AuditLog::new(body.action);
    log.user_id = body.user_id;
    log.username = body.username;
    log.object_type = body.object_type;
    log.object_id = body.object_id;
    log.object_path = body.object_path;
    log.detail = body.detail;
    log.ip = body.ip;
    if !body.result.is_empty() {
        log.result = body.result;
    }
    audit::record_with_events(&state.db, &state.events, log).await;
    Ok(Json(json!({ "recorded": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostNotificationBody {
    scope: Scope,
    #[serde(default)]
    kind: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    action_app: Option<String>,
    #[serde(default)]
    action_params: Option<Value>,
}

async fn notifications_push(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<HostNotificationBody>,
) -> AppResult<Json<Value>> {
    let recipients = match body.scope {
        Scope::All => crate::notifications::active_user_ids(&state.db).await?,
        Scope::Admins => crate::notifications::active_admin_ids(&state.db).await?,
        Scope::User { user_id } => vec![user_id],
        Scope::UserAndAdmins { user_id } => {
            let mut ids = crate::notifications::active_admin_ids(&state.db).await?;
            ids.push(user_id);
            ids
        }
        Scope::Users { user_ids } => user_ids,
    };
    let app_id = app.app_id.clone();
    let app_name = app.name.clone();
    let mut notif = crate::notifications::NewNotification::new(
        app_id.clone(),
        app_name,
        if body.kind.trim().is_empty() {
            "info".to_string()
        } else {
            body.kind
        },
        body.title,
    )
    .body(body.body);
    let action_app = body.action_app.or(Some(app_id));
    if let Some(target) = action_app {
        notif = notif.action(target, body.action_params);
    }
    let delivered =
        crate::notifications::create_for_users(&state.db, &state.events, recipients, notif).await;
    Ok(Json(json!({ "delivered": delivered })))
}

// ------------------------------------------------------ window sessions

/// A session for an account's window of one app on the server (*3*, bound
/// and scoped since *8*; see `auth::window`): its page at `localUrl` +
/// `/?window=<app>` shows that window alone. The request names the window's
/// app (`{"app": "files"}`): one of File Station, Mail, Resource Monitor and
/// Activity Logs, which the account may open now, and which the account
/// allowed the calling app to open as it. The session reaches only that
/// app's routes, from this server, for `WINDOW_SESSION_HOURS`.
async fn window_session_open(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> AppResult<Response> {
    use crate::auth::{session, window};
    let target = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("app").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    if target.is_empty() {
        return Err(AppError::bad_request(
            "name the window's app: {\"app\": \"files\"} (host API 8)",
        ));
    }
    let user = acting_user(&state, id).await?;
    if let Some(refusal) = window::refusal(&target) {
        return Ok((
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "forbidden", "message": refusal}})),
        )
            .into_response());
    }
    if !super::proxy::may_open(&state, &user, &app).await? {
        return Err(AppError::Forbidden(
            "this account may not open the app that asks for its window",
        ));
    }
    if !access::app_access(&state.db, &user, &target).await?.allowed {
        return Err(AppError::Forbidden(
            "this account may not open the app whose window is asked for",
        ));
    }
    if !window::consented(&state.db, user.id, &app.app_id, &target).await? {
        let message = format!(
            "{} opens {} windows as {} once allowed in Control Panel → Profile → Apps that open windows as you",
            access::app_label(&app.app_id),
            access::app_label(&target),
            user.username,
        );
        return Ok((
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "consent_required", "message": message}})),
        )
            .into_response());
    }
    let scope = window::WindowScope {
        app: target.clone(),
        caller: app.app_id.clone(),
        role: user.role.as_str().to_string(),
    };
    let made = session::create_window(&state.db, user.id, &scope).await?;
    let mut log = AuditLog::new("auth.window_session");
    log.user_id = Some(user.id);
    log.username = user.username.clone();
    log.object_type = "session".into();
    log.object_id = made.session_id.clone();
    log.detail = format!(
        "a {} window on the server, opened by {}",
        access::app_label(&target),
        access::app_label(&app.app_id)
    );
    log.ip = "127.0.0.1".into();
    audit::record_with_events(&state.db, &state.events, log).await;
    Ok(Json(json!({
        "cookie": session::SESSION_COOKIE,
        "token": made.token,
        "sessionId": made.session_id,
        "expiresAt": made.expires_at,
        "app": target,
    }))
    .into_response())
}

/// End a window session ([`window_session_open`]) of the account.
async fn window_session_close(
    State(state): State<AppState>,
    Path((id, session_id)): Path<(i64, String)>,
) -> AppResult<Json<Value>> {
    let closed = sqlx::query(
        "UPDATE sessions SET revoked_at = ? WHERE id = ? AND user_id = ? AND user_agent = ? AND revoked_at IS NULL",
    )
    .bind(crate::db::now_ms())
    .bind(&session_id)
    .bind(id)
    .bind(crate::auth::session::WINDOW_SESSION_AGENT)
    .execute(&state.db)
    .await?
    .rows_affected();
    Ok(Json(json!({ "closed": closed > 0 })))
}

// ------------------------------------------------------------- commands

fn terminal_error(error: crate::terminal::TerminalError) -> Response {
    use crate::terminal::TerminalError;
    let (status, code, detail, message) = match error {
        TerminalError::Off => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "terminal_off",
            String::new(),
            TerminalError::Off.to_string(),
        ),
        TerminalError::Refused { code, message } => {
            (axum::http::StatusCode::CONFLICT, "refused", code, message)
        }
        TerminalError::Io(message) => (
            axum::http::StatusCode::BAD_GATEWAY,
            "terminal_io",
            String::new(),
            message,
        ),
    };
    (
        status,
        Json(json!({"error": {"code": code, "detail": detail, "message": message}})),
    )
        .into_response()
}

async fn terminal_status() -> Response {
    match crate::terminal::TerminalClient::default().status().await {
        Ok(status) => Json(status).into_response(),
        Err(error) => terminal_error(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunBody {
    user_id: i64,
    command: String,
    timeout_secs: u32,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    env: std::collections::BTreeMap<String, String>,
}

fn checked_run(body: &RunBody) -> AppResult<u32> {
    if !crate::terminal::valid_env(&body.env) {
        return Err(AppError::bad_request(
            "at most 32 environment variables, named with letters, digits and _ (16 KiB in all)",
        ));
    }
    if body.command.trim().is_empty() || body.command.len() > crate::terminal::MAX_RUN_COMMAND {
        return Err(AppError::bad_request("the command is empty or too long"));
    }
    if body
        .run_id
        .as_deref()
        .is_some_and(|id| !crate::terminal::valid_run_id(id))
    {
        return Err(AppError::bad_request(
            "a run id is 1-64 letters, digits, - and _",
        ));
    }
    Ok(body.timeout_secs.clamp(1, crate::terminal::MAX_RUN_SECS))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunResultBody {
    user_id: i64,
    run_id: String,
    #[serde(default)]
    wait_secs: u32,
}

/// The answer of a kept command (`/v1/…/run-result`).
async fn run_result(
    state: &AppState,
    client: crate::terminal::TerminalClient,
    body: RunResultBody,
) -> Response {
    if !crate::terminal::valid_run_id(&body.run_id) {
        return AppError::bad_request("a run id is 1-64 letters, digits, - and _").into_response();
    }
    if let Err(error) = acting_user(state, body.user_id).await {
        return error.into_response();
    }
    match client
        .run_result(body.user_id, &body.run_id, body.wait_secs)
        .await
    {
        Ok(Some(output)) => {
            let mut answer = serde_json::to_value(output).unwrap_or_else(|_| json!({}));
            answer["state"] = json!("done");
            Json(answer).into_response()
        }
        Ok(None) => Json(json!({"state": "running"})).into_response(),
        Err(error) => terminal_error(error),
    }
}

async fn terminal_run_result(
    State(state): State<AppState>,
    Json(body): Json<RunResultBody>,
) -> Response {
    run_result(&state, crate::terminal::TerminalClient::default(), body).await
}

async fn sandbox_run_result(
    State(state): State<AppState>,
    Json(body): Json<RunResultBody>,
) -> Response {
    let client = crate::sandbox::client(&state.config);
    run_result(&state, client, body).await
}

async fn terminal_run(State(state): State<AppState>, Json(body): Json<RunBody>) -> Response {
    let secs = match checked_run(&body) {
        Ok(secs) => secs,
        Err(error) => return error.into_response(),
    };
    let user = match acting_user(&state, body.user_id).await {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    let name = user.username.to_ascii_lowercase();
    match crate::terminal::TerminalClient::default()
        .run_with(
            user.id,
            &name,
            &body.command,
            secs,
            body.run_id.as_deref(),
            &body.env,
        )
        .await
    {
        Ok(output) => Json(output).into_response(),
        Err(error) => terminal_error(error),
    }
}

async fn sandbox_allowed(State(state): State<AppState>, Path(user_id): Path<i64>) -> Json<Value> {
    let allowed = state.config.docker_enabled && crate::sandbox::allowed(&state.db, user_id).await;
    Json(json!({ "allowed": allowed }))
}

async fn sandbox_run(State(state): State<AppState>, Json(body): Json<RunBody>) -> Response {
    let secs = match checked_run(&body) {
        Ok(secs) => secs,
        Err(error) => return error.into_response(),
    };
    if !body.env.is_empty() {
        return AppError::bad_request("sandbox commands take no environment").into_response();
    }
    let user = match acting_user(&state, body.user_id).await {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    if !(state.config.docker_enabled && crate::sandbox::allowed(&state.db, user.id).await) {
        return AppError::Forbidden("this account has no Terminal sandbox").into_response();
    }
    if let Err(error) = crate::sandbox::ready_home(&state.db, &state.storage, &user).await {
        return error.into_response();
    }
    let name = user.username.to_ascii_lowercase();
    match crate::sandbox::client(&state.config)
        .run_kept(user.id, &name, &body.command, secs, body.run_id.as_deref())
        .await
    {
        Ok(output) => Json(output).into_response(),
        Err(error) => terminal_error(error),
    }
}

// ---------------------------------------------------------------- files

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileBody {
    user_id: i64,
    #[serde(default)]
    path: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    max_bytes: Option<u64>,
}

async fn files_list(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let listing = ops::list(
        &state.db,
        &state.storage,
        &user,
        &body.path,
        None,
        "name",
        "asc",
        1,
        500,
    )
    .await?;
    Ok(Json(json!(listing)))
}

async fn files_read(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let preview =
        ops::text_preview(&state.db, &state.storage, &user, &body.path, body.max_bytes).await?;
    Ok(Json(json!(preview)))
}

async fn files_search(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let path = if body.path.is_empty() {
        "/"
    } else {
        &body.path
    };
    let found = ops::search(
        &state.db,
        &state.storage,
        &user,
        path,
        &body.query,
        None,
        1,
        100,
    )
    .await?;
    Ok(Json(json!(found)))
}

/// The most an app writes in one file through the host.
const MAX_WRITE_BYTES: usize = 10 * 1024 * 1024;

async fn files_write(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    let user = acting_user(&state, body.user_id).await?;
    if body.content.len() > MAX_WRITE_BYTES {
        return Err(AppError::PayloadTooLarge(
            "files written by apps are at most 10 MB",
        ));
    }
    let (entry, existed) = write_file(&state, &user, &body.path, body.content.as_bytes()).await?;
    Ok(Json(json!({ "entry": entry, "existed": existed })))
}

/// The most `/v1/files/bytes` reads or writes.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Write a file for the account (replacing one there), with File Station's
/// checks and quota and live updates for open windows: its entry, and
/// whether a file was there before.
async fn write_file(
    state: &AppState,
    user: &AuthUser,
    path: &str,
    content: &[u8],
) -> AppResult<(crate::storage::ops::EntryDto, bool)> {
    use crate::storage::ops;
    use tokio::io::AsyncWriteExt;
    let path = path.trim_end_matches('/');
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (if dir.is_empty() { "/" } else { dir }, name),
        _ => {
            return Err(AppError::bad_request(
                "give the file's full path, like /notes/todo.txt",
            ))
        }
    };
    let existed = ops::stat(&state.db, &state.storage, user, path)
        .await
        .is_ok();
    let size = content.len() as u64;
    let mut plan = ops::plan_upload(&state.db, &state.storage, user, dir, name, true, size).await?;
    if let Err(error) = plan.file.write_all(content).await {
        ops::abort_upload(&state.db, user, plan).await;
        return Err(AppError::internal(format!(
            "cannot write the file: {error}"
        )));
    }
    let entry = ops::commit_upload(&state.db, &state.storage, user, plan, size).await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        user,
        "upload",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        true,
    )
    .await;
    Ok((entry, existed))
}

/// POST /v1/files/bytes — a file of the account, as it is.
async fn files_bytes(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Response> {
    use crate::storage::{ops, safe_path, safe_path::Access};
    use tokio::io::AsyncReadExt;
    let too_large =
        || AppError::PayloadTooLarge("files apps read through the host are at most 64 MiB");
    let user = acting_user(&state, body.user_id).await?;
    let resolved =
        ops::require_file(&state.db, &state.storage, &user, &body.path, Access::Read).await?;
    // Read the file that was checked, as File Station does: one descriptor
    // that follows no link, on the same inode (the account may swap the
    // name for a link in the meantime).
    let checked = tokio::fs::symlink_metadata(&resolved.physical).await?;
    if checked.len() > MAX_BYTES as u64 {
        return Err(too_large());
    }
    let file = safe_path::open_read_no_follow_async(&resolved.physical).await?;
    safe_path::verify_same_inode(&file.metadata().await?, &checked)?;
    let mut bytes = Vec::with_capacity(checked.len() as usize);
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX_BYTES {
        return Err(too_large());
    }
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BytesTarget {
    user_id: i64,
    path: String,
}

/// PUT /v1/files/bytes?userId=&path= — write a file of the account.
async fn files_put_bytes(
    State(state): State<AppState>,
    Query(target): Query<BytesTarget>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let user = acting_user(&state, target.user_id).await?;
    if body.len() > MAX_BYTES {
        return Err(AppError::PayloadTooLarge(
            "files apps write through the host are at most 64 MiB",
        ));
    }
    let (entry, existed) = write_file(&state, &user, &target.path, &body).await?;
    Ok(Json(json!({ "entry": entry, "existed": existed })))
}

async fn files_mkdir(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let entry = ops::mkdir(&state.db, &state.storage, &user, &body.path).await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        &user,
        "mkdir",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        false,
    )
    .await;
    Ok(Json(json!({ "entry": entry })))
}
