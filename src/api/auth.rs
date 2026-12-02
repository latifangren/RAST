//! Authentication, session and first-run setup endpoints.

use std::{collections::BTreeMap, sync::OnceLock};

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::{
    access::{self, app_label},
    audit::{self, AuditLog},
    auth::{self, csrf, password, session, totp, AuthUser, PeerAddr, Role},
    db,
    error::{AppError, AppResult},
    state::AppState,
    users::{self, UserDto},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/me", get(me))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/password", post(change_password))
        .route(
            "/api/auth/sessions",
            get(list_sessions).delete(revoke_all_sessions),
        )
        .route("/api/auth/sessions/{id}", delete(revoke_session))
        .route("/api/auth/2fa", get(two_factor_status))
        .route("/api/auth/2fa/setup", post(two_factor_setup))
        .route("/api/auth/2fa/confirm", post(two_factor_confirm))
        .route(
            "/api/auth/2fa/recovery-codes",
            post(two_factor_regenerate_codes),
        )
        .route("/api/auth/2fa/disable", post(two_factor_disable))
        .route(
            "/api/auth/window-consents",
            get(window_consents).post(allow_window),
        )
        .route(
            "/api/auth/window-consents/{caller}/{app}",
            delete(withdraw_window),
        )
}

fn peer_ip(peer: PeerAddr) -> std::net::IpAddr {
    peer.0.ip()
}

/// Constant-time-ish dummy hash so unknown usernames cost the same as known
/// ones (mitigates username enumeration by timing).
fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        password::hash_password("Dummy-Password-For-Timing-1!")
            .unwrap_or_else(|_| "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2g".into())
    })
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    pub user: UserDto,
    pub csrf_token: String,
    pub expires_at: i64,
}

/// POST /api/auth/login
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<LoginRequest>,
) -> AppResult<Response> {
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config);
    let ip_str = ip.to_string();
    let username_raw = body.username.trim().to_string();

    // Cheap input sanity checks before any expensive work.
    if username_raw.is_empty() || username_raw.len() > 64 || body.password.len() > 512 {
        return Err(AppError::Unauthorized("invalid username or password"));
    }

    // IP-based throttle first: protects against password spraying.
    match state.login_ip_limiter.check(&ip_str) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many login attempts, try again later",
            })
        }
    }
    let user_key = username_raw.to_ascii_lowercase();
    match state.login_user_limiter.check(&user_key) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many login attempts for this account, try again later",
            })
        }
    }

    // Persistent lockout of this name from this address after repeated
    // failures (auth::lockout). Names without an account lock the same way,
    // so the answers never tell which names exist.
    if let Some(retry_after_secs) = auth::lockout::locked(&state.db, &user_key, &ip_str).await? {
        return Err(AppError::TooManyRequests {
            retry_after_secs,
            message: auth::lockout::LOCKED,
        });
    }

    let row = sqlx::query(
        "SELECT id, username, display_name, password_hash, role, active, quota_bytes,
                must_change_password
         FROM users WHERE username = ?",
    )
    .bind(&username_raw)
    .fetch_optional(&state.db)
    .await?;

    let Some(row) = row else {
        // Burn comparable CPU for unknown users.
        let _ =
            password::verify_password_async(body.password.clone(), dummy_hash().to_string()).await;
        let lockout = crate::security::policy::current();
        let locked = auth::lockout::failed(&state.db, &user_key, &ip_str, &lockout).await?;
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.login")
                .anonymous(&username_raw)
                .failure()
                .detail("unknown username")
                .ip(&ip_str),
        )
        .await;
        crate::security::autoblock::failed_sign_in(&state, ip).await;
        return Err(sign_in_failed(locked, &lockout));
    };

    let user_id: i64 = row.get("id");
    let username: String = row.get("username");
    let active: bool = row.get("active");
    let stored_hash: String = row.get("password_hash");
    let now = db::now_ms();

    // The password first, also for a disabled account: a wrong password
    // gets the same answer (and takes the same time) whatever the account.
    let ok = password::verify_password_async(body.password.clone(), stored_hash.clone()).await?;
    if !ok {
        let lockout = crate::security::policy::current();
        let locked = auth::lockout::failed(&state.db, &user_key, &ip_str, &lockout).await?;
        if locked {
            account_noted(&state, user_id, "locked", false);
        }
        sqlx::query(
            "INSERT INTO login_attempts (username, ip, success, created_at) VALUES (?, ?, 0, ?)",
        )
        .bind(&username)
        .bind(&ip_str)
        .bind(now)
        .execute(&state.db)
        .await?;
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.login")
                .object("user", user_id.to_string())
                .anonymous(&username)
                .failure()
                .detail(if locked {
                    format!(
                        "invalid password; locked from this address for {} minutes",
                        lockout.lockout_minutes
                    )
                } else {
                    "invalid password".to_string()
                })
                .ip(&ip_str),
        )
        .await;
        crate::security::autoblock::failed_sign_in(&state, ip).await;
        return Err(sign_in_failed(locked, &lockout));
    }
    if !active {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.login")
                .object("user", user_id.to_string())
                .anonymous(&username)
                .denied()
                .detail("account disabled")
                .ip(&ip_str),
        )
        .await;
        return Err(AppError::Unauthorized("account is disabled"));
    }
    auth::lockout::clear(&state.db, &user_key, &ip_str).await?;

    // Password verified: reset password failure counters and transparently upgrade weak hashes.
    let new_hash = if password::needs_rehash(&stored_hash) {
        password::hash_password_async(body.password.clone())
            .await
            .ok()
    } else {
        None
    };
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if totp::is_enabled(&state.db, user_id).await? {
        sqlx::query(
            "UPDATE users SET failed_attempts = 0, locked_until = 0,
                    password_hash = COALESCE(?, password_hash) WHERE id = ?",
        )
        .bind(new_hash)
        .bind(user_id)
        .execute(&state.db)
        .await?;
        let challenge = totp::create_challenge(&state.db, user_id, &ip_str, &user_agent).await?;
        let mut response = Json(serde_json::json!({
            "twoFactorRequired": true,
            "challengeToken": challenge.token,
            "expiresAt": challenge.expires_at,
        }))
        .into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    }

    sqlx::query(
        "UPDATE users SET failed_attempts = 0, locked_until = 0, last_login_at = ?,
                password_hash = COALESCE(?, password_hash) WHERE id = ?",
    )
    .bind(now)
    .bind(new_hash)
    .bind(user_id)
    .execute(&state.db)
    .await?;
    sqlx::query(
        "INSERT INTO login_attempts (username, ip, success, created_at) VALUES (?, ?, 1, ?)",
    )
    .bind(&username)
    .bind(&ip_str)
    .bind(now)
    .execute(&state.db)
    .await?;
    state.login_user_limiter.reset(&user_key);
    // The address's failures still count (someone with an account of their
    // own could otherwise wipe them between guesses); only this sign-in
    // does not.
    state.login_ip_limiter.forget_one(&ip_str);

    issue_login_session(
        &state,
        user_id,
        &username,
        &ip_str,
        &user_agent,
        "auth.login",
        None,
    )
    .await
}

/// The answer to a wrong password (or a name without an account): the same
/// for every name, 429 when this failure locked the name from the address.
fn sign_in_failed(locked: bool, lockout: &crate::security::policy::Policy) -> AppError {
    if locked {
        AppError::TooManyRequests {
            retry_after_secs: (lockout.lockout_minutes * 60) as u64,
            message: auth::lockout::LOCKED,
        }
    } else {
        AppError::Unauthorized("invalid username or password")
    }
}

async fn issue_login_session(
    state: &AppState,
    user_id: i64,
    username: &str,
    ip_str: &str,
    user_agent: &str,
    audit_action: &'static str,
    detail: Option<&str>,
) -> AppResult<Response> {
    let new_session = session::create(
        &state.db,
        user_id,
        state.config.session_ttl_hours,
        ip_str,
        user_agent,
    )
    .await?;
    let csrf_token = csrf::token(&state.secrets, &new_session.session_id);
    sessions_changed(state, user_id);
    account_noted(state, user_id, "signed_in", false);

    let mut log = AuditLog::new(audit_action)
        .object("user", user_id.to_string())
        .anonymous(username)
        .success()
        .ip(ip_str);
    if let Some(d) = detail {
        log = log.detail(d);
    }
    audit::record_with_events(&state.db, &state.events, log).await;

    let record = users::find_by_id(&state.db, user_id)
        .await?
        .ok_or(AppError::internal("user vanished during login"))?;
    let cookie = auth::session_cookie(
        &new_session.token,
        state.config.session_ttl_hours,
        state.config.secure_cookies,
    );
    let body = LoginResponse {
        user: UserDto::from(record),
        csrf_token,
        expires_at: new_session.expires_at,
    };
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(|_| AppError::internal("invalid cookie"))?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeResponse {
    pub user: UserDto,
    pub csrf_token: String,
    pub session_expires_at: i64,
    pub features: Features,
    /// Effective application permissions and group memberships for the
    /// launcher/UI. Group policy can hide or read-only-limit an application.
    pub permissions: PermissionsDto,
    pub server_time: i64,
    /// Active server-wide 2FA enforcement policy ("off" | "admins" | "all").
    pub require_two_factor: String,
    /// True when policy requires this signed-in account to enroll in 2FA before using RAST.
    pub must_setup_two_factor: bool,
    /// Sign the browser out after this many minutes without input (0 = never;
    /// Control Panel → Security).
    pub idle_logout_minutes: i64,
    /// A session of an app's window on the server (`session::WINDOW_SESSION_AGENT`):
    /// the page shows the one window its address names (`?window=<appId>`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub window: bool,
    /// The one app a window session opens (host API 8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_app: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPermissionDto {
    pub allowed: bool,
    pub read_only: bool,
    pub label: String,
    /// False when the app was uninstalled in App Center (then `allowed`
    /// is false for everyone, administrators included).
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsDto {
    pub apps: BTreeMap<String, AppPermissionDto>,
    pub groups: Vec<access::GroupRef>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Features {
    pub docker: bool,
    pub apps: bool,
    pub backup: bool,
    pub monitor: bool,
    pub activity_logs: bool,
    pub file_station: bool,
}

/// GET /api/auth/me
pub async fn me(
    State(state): State<AppState>,
    user: AuthUser,
    scope: Option<axum::Extension<auth::window::WindowScope>>,
) -> AppResult<Json<MeResponse>> {
    let scope = scope.map(|axum::Extension(scope)| scope);
    let record = users::find_by_id(&state.db, user.id)
        .await?
        .ok_or(AppError::Unauthorized("account no longer exists"))?;
    let session: Option<(i64, String)> = sqlx::query_as(
        "SELECT expires_at, user_agent FROM sessions WHERE id = ? AND revoked_at IS NULL",
    )
    .bind(&user.session_id)
    .fetch_optional(&state.db)
    .await?;
    let window = session
        .as_ref()
        .is_some_and(|(_, agent)| agent == crate::auth::session::WINDOW_SESSION_AGENT);
    let expires_at = session
        .map(|(expires, _)| expires)
        .unwrap_or_else(|| db::now_ms() + state.config.session_ttl_hours * 3_600_000);
    let mut apps = BTreeMap::new();
    for app_id in access::app_ids() {
        let grant = access::app_access(&state.db, &user, &app_id).await?;
        // A window session (host API 8) opens its own app only.
        let in_scope = scope.as_ref().is_none_or(|scope| scope.app == app_id);
        apps.insert(
            app_id.clone(),
            AppPermissionDto {
                allowed: grant.allowed && in_scope,
                read_only: grant.read_only,
                label: app_label(&app_id),
                installed: grant.fallback != "not-installed",
            },
        );
    }
    let allowed = |app: &str| apps.get(app).is_some_and(|entry| entry.allowed);
    let groups = access::group_refs_for_user(&state.db, user.id).await?;
    let policy = totp::enforcement_policy(&state.db).await;
    let must_setup_two_factor = policy.applies_to(record.role) && !record.two_factor_enabled;
    Ok(Json(MeResponse {
        csrf_token: csrf::token(&state.secrets, &user.session_id),
        session_expires_at: expires_at,
        features: Features {
            docker: state.docker.enabled,
            apps: state.docker.enabled && allowed("applications"),
            backup: allowed("backup"),
            monitor: allowed("monitor"),
            activity_logs: allowed("logs"),
            file_station: allowed("files"),
        },
        permissions: PermissionsDto { apps, groups },
        server_time: db::now_ms(),
        require_two_factor: policy.as_str().to_string(),
        must_setup_two_factor,
        idle_logout_minutes: if window {
            0
        } else {
            crate::security::policy::current().idle_logout_minutes
        },
        user: UserDto::from(record),
        window,
        window_app: scope.map(|scope| scope.app),
    }))
}

/// POST /api/auth/logout
/// Tell the account (Control Panel → Profile) and administrators (Users)
/// that its sessions changed.
pub(crate) fn sessions_changed(state: &AppState, user_id: i64) {
    state.events.publish_user_and_admin(
        "session.changed",
        user_id,
        serde_json::json!({ "userId": user_id }),
    );
}

/// Tell administrators (Users) about an account change that is no edit of
/// its settings: a sign-in, a lockout, a new password.
pub(crate) fn account_noted(state: &AppState, user_id: i64, event: &str, to_user: bool) {
    let data = serde_json::json!({ "userId": user_id, "event": event });
    if to_user {
        state
            .events
            .publish_user_and_admin("user.changed", user_id, data);
    } else {
        state.events.publish_admin("user.changed", data);
    }
}

pub async fn logout(State(state): State<AppState>, user: AuthUser) -> AppResult<Response> {
    session::revoke(&state.db, &user.session_id).await?;
    sessions_changed(&state, user.id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.logout").actor(&user).success(),
    )
    .await;
    let mut response = Json(serde_json::json!({"ok": true})).into_response();
    for cookie in auth::clear_cookies(state.config.secure_cookies) {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

/// Check the signed-in account's own password (password change, recovery
/// codes, turning 2FA off). Each try counts against the account's sign-in
/// attempts, so a session cannot guess the password without limit.
async fn current_password(state: &AppState, user: &AuthUser, password: &str) -> AppResult<bool> {
    let key = user.username.to_ascii_lowercase();
    if let auth::rate_limit::Decision::Limited { retry_after_secs } =
        state.login_user_limiter.check(&key)
    {
        return Err(AppError::TooManyRequests {
            retry_after_secs,
            message: "too many password attempts for this account, try again later",
        });
    }
    users::verify_password(&state.db, user.id, password).await
}

/// POST /api/auth/password
pub async fn change_password(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<ChangePasswordRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let ok = current_password(&state, &user, &body.current_password).await?;
    if !ok {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.password_change").actor(&user).denied(),
        )
        .await;
        return Err(AppError::Unauthorized("current password is incorrect"));
    }
    if body.new_password == body.current_password {
        return Err(AppError::bad_request(
            "new password must differ from the current password",
        ));
    }
    users::set_password(
        &state.db,
        user.id,
        &body.new_password,
        false,
        Some(&user.session_id),
    )
    .await?;
    sessions_changed(&state, user.id);
    account_noted(&state, user.id, "password", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.password_change").actor(&user).success(),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true})))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDto {
    pub id: String,
    pub ip: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub current: bool,
}

/// GET /api/auth/sessions
pub async fn list_sessions(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<SessionDto>>> {
    let rows = sqlx::query(
        "SELECT id, ip, user_agent, created_at, last_seen_at, expires_at
         FROM sessions WHERE user_id = ? AND revoked_at IS NULL AND expires_at > ?
         ORDER BY last_seen_at DESC",
    )
    .bind(user.id)
    .bind(db::now_ms())
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                let id: String = r.get("id");
                SessionDto {
                    current: id == user.session_id,
                    id,
                    ip: r.get("ip"),
                    user_agent: r.get("user_agent"),
                    created_at: r.get("created_at"),
                    last_seen_at: r.get("last_seen_at"),
                    expires_at: r.get("expires_at"),
                }
            })
            .collect(),
    ))
}

/// DELETE /api/auth/sessions/{id}
pub async fn revoke_session(
    State(state): State<AppState>,
    user: AuthUser,
    Path(session_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let owner: Option<i64> = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = ?")
        .bind(&session_id)
        .fetch_optional(&state.db)
        .await?;
    let owner_id = match owner {
        Some(owner_id) if owner_id == user.id || user.is_admin() => owner_id,
        _ => return Err(AppError::NotFound("session not found")),
    };
    session::revoke(&state.db, &session_id).await?;
    sessions_changed(&state, owner_id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.session_revoke")
            .actor(&user)
            .object("session", session_id)
            .success(),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true})))
}

/// DELETE /api/auth/sessions — revoke every other session of the current user.
pub async fn revoke_all_sessions(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    let n = session::revoke_all_for_user(&state.db, user.id, Some(&user.session_id)).await?;
    sessions_changed(&state, user.id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.session_revoke_all")
            .actor(&user)
            .success()
            .detail(format!("{n} sessions revoked")),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true, "revoked": n})))
}

// ---------------------------------------------------------------------------
// First-run setup
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    pub setup_required: bool,
    pub token_required: bool,
    pub version: &'static str,
    pub product: &'static str,
}

/// GET /api/setup/status
pub async fn setup_status(State(state): State<AppState>) -> Json<SetupStatus> {
    Json(SetupStatus {
        setup_required: !db::has_admin(&state.db).await,
        token_required: state.config.setup_token_required,
        version: crate::VERSION,
        product: crate::NAME,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRequest {
    #[serde(default)]
    pub token: Option<String>,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// POST /api/setup — create the first administrator exactly once.
///
/// This endpoint is disabled as soon as an active admin exists. When
/// `setup_token_required` is set (default) the operator must first run
/// `rast setup-token` on the server and paste the printed token.
pub async fn setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<SetupRequest>,
) -> AppResult<Response> {
    if db::has_admin(&state.db).await {
        return Err(AppError::Forbidden("setup has already been completed"));
    }
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config).to_string();
    if state.config.setup_token_required {
        let provided = body.token.as_deref().unwrap_or("").trim().to_string();
        if provided.is_empty() {
            return Err(AppError::Forbidden(
                "a setup token is required; run `rast setup-token` on the server",
            ));
        }
        let expires: Option<i64> = db::get_setting(&state.db, "setup_token_expires")
            .await
            .and_then(|v| v.parse().ok());
        let stored_hash = db::get_setting(&state.db, "setup_token_hash").await;
        let valid = match (stored_hash, expires) {
            (Some(hash), Some(exp)) if exp > db::now_ms() => {
                let provided_hash = hex::encode(Sha256::digest(provided.as_bytes()));
                use subtle::ConstantTimeEq;
                provided_hash.as_bytes().ct_eq(hash.as_bytes()).into()
            }
            _ => false,
        };
        if !valid {
            audit::record_with_events(
                &state.db,
                &state.events,
                AuditLog::new("setup")
                    .anonymous(&body.username)
                    .denied()
                    .detail("invalid or expired setup token")
                    .ip(&ip),
            )
            .await;
            return Err(AppError::Forbidden(
                "invalid or expired setup token; generate a new one with `rast setup-token`",
            ));
        }
    }
    let user = users::create(
        &state.db,
        &state.config,
        &body.username,
        &body.password,
        Role::Admin,
        body.display_name.as_deref(),
        Some(0),
    )
    .await?;
    // Invalidate the token: one-shot.
    let _ = db::set_setting(&state.db, "setup_token_hash", "").await;
    let _ = db::set_setting(&state.db, "setup_token_expires", "0").await;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("setup")
            .object("user", user.id.to_string())
            .anonymous(&user.username)
            .success()
            .detail("first administrator created via setup endpoint")
            .ip(&ip),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "user": UserDto::from(user),
            "message": "administrator created; sign in to continue"
        })),
    )
        .into_response())
}

/// Issue a one-shot setup token (used by `rast setup-token`).
pub async fn issue_setup_token(pool: &sqlx::SqlitePool) -> AppResult<String> {
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let token = format!("rast_setup_{}", hex::encode(bytes));
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    db::set_setting(pool, "setup_token_hash", &hash).await?;
    db::set_setting(
        pool,
        "setup_token_expires",
        &(db::now_ms() + 3_600_000).to_string(),
    )
    .await?;
    Ok(token)
}

// ---------------------------------------------------------------------------
// Two-factor authentication (TOTP + recovery codes)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginTwoFactorRequest {
    pub challenge_token: String,
    pub code: String,
}

/// POST /api/auth/login/2fa — complete a password-verified login with a TOTP or recovery code.
pub async fn login_2fa(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<LoginTwoFactorRequest>,
) -> AppResult<Response> {
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config);
    let ip_str = ip.to_string();
    match state.login_ip_limiter.check(&ip_str) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many verification attempts, try again later",
            });
        }
    }
    let token = body.challenge_token.trim();
    let code = body.code.trim();
    if token.is_empty() || code.is_empty() || code.len() > 32 {
        return Err(AppError::Unauthorized("invalid verification code"));
    }
    let Some(challenge) = totp::lookup_challenge(&state.db, token).await? else {
        return Err(AppError::Unauthorized(
            "verification session expired; sign in again",
        ));
    };
    let Some(user) = users::find_by_id(&state.db, challenge.user_id).await? else {
        let _ = totp::delete_challenge(&state.db, &challenge.id).await;
        return Err(AppError::Unauthorized("account no longer exists"));
    };
    if !user.active {
        let _ = totp::delete_challenge(&state.db, &challenge.id).await;
        return Err(AppError::Unauthorized("account is disabled"));
    }

    match totp::verify_user_second_factor(&state.db, &state.secrets, user.id, code).await? {
        Some(used_recovery) => {
            totp::delete_challenge(&state.db, &challenge.id).await?;
            let now = db::now_ms();
            sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
                .bind(now)
                .bind(user.id)
                .execute(&state.db)
                .await?;
            sqlx::query(
                "INSERT INTO login_attempts (username, ip, success, created_at) VALUES (?, ?, 1, ?)",
            )
            .bind(&user.username)
            .bind(&ip_str)
            .bind(now)
            .execute(&state.db)
            .await?;
            state
                .login_user_limiter
                .reset(&user.username.to_ascii_lowercase());
            state.login_ip_limiter.forget_one(&ip_str);
            let ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or(&challenge.user_agent)
                .to_string();
            let detail = if used_recovery {
                Some("signed in with 2FA recovery code")
            } else {
                Some("signed in with 2FA TOTP")
            };
            issue_login_session(
                &state,
                user.id,
                &user.username,
                &ip_str,
                &ua,
                "auth.login",
                detail,
            )
            .await
        }
        None => {
            let exhausted = totp::record_challenge_failure(&state.db, &challenge.id).await?;
            audit::record_with_events(
                &state.db,
                &state.events,
                AuditLog::new("auth.login_2fa")
                    .object("user", user.id.to_string())
                    .anonymous(&user.username)
                    .failure()
                    .detail(if exhausted {
                        "invalid 2FA code; challenge expired after too many attempts"
                    } else {
                        "invalid 2FA code"
                    })
                    .ip(&ip_str),
            )
            .await;
            crate::security::autoblock::failed_sign_in(&state, ip).await;
            if exhausted {
                Err(AppError::Unauthorized(
                    "too many invalid codes; please sign in again",
                ))
            } else {
                Err(AppError::Unauthorized(
                    "invalid verification code; try again or use a recovery code",
                ))
            }
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoFactorStatusResponse {
    pub enabled: bool,
    pub confirmed_at: Option<i64>,
    pub recovery_codes_remaining: i64,
    pub required: bool,
    pub policy: String,
}

/// GET /api/auth/2fa
pub async fn two_factor_status(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<TwoFactorStatusResponse>> {
    let st = totp::status(&state.db, user.id).await?;
    let policy = totp::enforcement_policy(&state.db).await;
    Ok(Json(TwoFactorStatusResponse {
        enabled: st.enabled,
        confirmed_at: st.confirmed_at,
        recovery_codes_remaining: st.recovery_codes_remaining,
        required: policy.applies_to(user.role),
        policy: policy.as_str().to_string(),
    }))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoFactorSetupResponse {
    pub secret: String,
    pub otpauth_url: String,
    pub qr_svg: String,
    pub issuer: String,
    pub account: String,
}

/// POST /api/auth/2fa/setup — start enrollment and return QR SVG + Base32 secret.
pub async fn two_factor_setup(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<TwoFactorSetupResponse>> {
    let secret = totp::begin_enrollment(&state.db, &state.secrets, user.id).await?;
    let issuer = db::get_setting(&state.db, "siteName")
        .await
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::NAME.to_string());
    let otpauth_url = totp::otpauth_uri(&issuer, &user.username, &secret);
    let qr_svg = totp::render_qr_svg(&otpauth_url)?;
    Ok(Json(TwoFactorSetupResponse {
        secret,
        otpauth_url,
        qr_svg,
        issuer,
        account: user.username,
    }))
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorConfirmRequest {
    pub code: String,
    /// The account's current password: a session alone (a stolen cookie)
    /// cannot put its own authenticator on the account.
    #[serde(default)]
    pub password: String,
}

/// POST /api/auth/2fa/confirm — check the current password, verify one
/// 6-digit code, activate 2FA, and return recovery codes.
pub async fn two_factor_confirm(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<TwoFactorConfirmRequest>,
) -> AppResult<Json<serde_json::Value>> {
    if body.password.is_empty() {
        return Err(AppError::Forbidden(
            "enter your current password to turn on two-factor authentication",
        ));
    }
    // 403 rather than 401: the session itself is fine, and a typo must not
    // sign the desktop out.
    if !current_password(&state, &user, &body.password).await? {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.2fa_enable")
                .actor(&user)
                .denied()
                .detail("current password is incorrect"),
        )
        .await;
        return Err(AppError::Forbidden("current password is incorrect"));
    }
    let recovery_codes =
        totp::confirm_enrollment(&state.db, &state.secrets, user.id, body.code.trim()).await?;
    account_noted(&state, user.id, "2fa_enabled", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.2fa_enable").actor(&user).success(),
    )
    .await;
    Ok(Json(serde_json::json!({
        "enabled": true,
        "recoveryCodes": recovery_codes,
    })))
}

#[derive(Debug, Deserialize)]
pub struct RegenerateCodesRequest {
    pub password: String,
    /// A current 6-digit code or one unused recovery code: new codes are a
    /// second factor too, so making them takes the second factor.
    #[serde(default)]
    pub code: String,
}

/// POST /api/auth/2fa/recovery-codes — replace recovery codes after a
/// password and second-factor check. The old codes stop working at once.
pub async fn two_factor_regenerate_codes(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<RegenerateCodesRequest>,
) -> AppResult<Json<serde_json::Value>> {
    if !totp::is_enabled(&state.db, user.id).await? {
        return Err(AppError::bad_request(
            "two-factor authentication is not enabled",
        ));
    }
    let code = body.code.trim();
    if code.is_empty() || code.len() > 32 {
        return Err(AppError::Forbidden(
            "enter a 6-digit code or a recovery code to make new recovery codes",
        ));
    }
    if !current_password(&state, &user, &body.password).await? {
        return Err(AppError::Unauthorized("current password is incorrect"));
    }
    // 403 rather than 401: the session itself is valid, and the desktop
    // signs out on any 401. Every try has already counted against the
    // account's password attempts above.
    if totp::verify_user_second_factor(&state.db, &state.secrets, user.id, code)
        .await?
        .is_none()
    {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.2fa_recovery_regenerate")
                .actor(&user)
                .denied()
                .detail("invalid 6-digit code or recovery code"),
        )
        .await;
        return Err(AppError::Forbidden("invalid 6-digit code or recovery code"));
    }
    let codes = totp::replace_recovery_codes(&state.db, user.id).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.2fa_recovery_regenerate")
            .actor(&user)
            .success(),
    )
    .await;
    Ok(Json(serde_json::json!({ "recoveryCodes": codes })))
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorDisableRequest {
    pub password: String,
    pub code: String,
}

/// POST /api/auth/2fa/disable — disable 2FA after verifying current password + 2FA code.
pub async fn two_factor_disable(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<TwoFactorDisableRequest>,
) -> AppResult<Json<serde_json::Value>> {
    if !totp::is_enabled(&state.db, user.id).await? {
        return Err(AppError::bad_request(
            "two-factor authentication is not enabled",
        ));
    }
    if totp::is_required_for(&state.db, user.role).await {
        return Err(AppError::Forbidden(
            "two-factor authentication is required by server policy and cannot be disabled",
        ));
    }
    if !current_password(&state, &user, &body.password).await? {
        return Err(AppError::Unauthorized("current password is incorrect"));
    }
    if totp::verify_user_second_factor(&state.db, &state.secrets, user.id, body.code.trim())
        .await?
        .is_none()
    {
        return Err(AppError::Unauthorized(
            "invalid 6-digit code or recovery code",
        ));
    }
    totp::disable(&state.db, user.id).await?;
    account_noted(&state, user.id, "2fa_disabled", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.2fa_disable").actor(&user).success(),
    )
    .await;
    Ok(Json(serde_json::json!({ "enabled": false })))
}

// ------------------------------------------------- window consents (B4)

/// What the account allowed: which app may open which app's windows on the
/// server as it (`auth::window`), and what it could allow.
async fn window_consent_view(state: &AppState, user: &AuthUser) -> AppResult<serde_json::Value> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT caller, app_id, created_at FROM window_consents WHERE user_id = ? ORDER BY caller, app_id",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let consents: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(caller, app, created_at)| {
            serde_json::json!({
                "caller": caller,
                "callerName": app_label(&caller),
                "app": app,
                "appName": app_label(&app),
                "createdAt": created_at,
            })
        })
        .collect();
    let mut callers = Vec::new();
    // Apps with a server of their own (the host API is theirs): RAST AI.
    for app in state.apps.list() {
        if app.spec.server.is_some() && crate::apphost::proxy::may_open(state, user, &app).await? {
            callers.push(serde_json::json!({"id": app.app_id, "name": app_label(&app.app_id)}));
        }
    }
    let mut apps = Vec::new();
    for app in auth::window::WINDOW_APPS {
        if access::app_access(&state.db, user, app).await?.allowed {
            apps.push(serde_json::json!({"id": app, "name": app_label(app)}));
        }
    }
    Ok(serde_json::json!({ "consents": consents, "callers": callers, "apps": apps }))
}

/// GET /api/auth/window-consents
async fn window_consents(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(window_consent_view(&state, &user).await?))
}

#[derive(Debug, Deserialize)]
pub struct AllowWindowRequest {
    pub caller: String,
    pub app: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub code: String,
}

/// POST /api/auth/window-consents — let `caller` open `app` windows as this
/// account. Asks for the password, and the 2FA code when 2FA is on: the
/// consent lets an app act in that app as the account.
async fn allow_window(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<AllowWindowRequest>,
) -> AppResult<Json<serde_json::Value>> {
    if let Some(refusal) = auth::window::refusal(&body.app) {
        return Err(AppError::BadRequest(refusal));
    }
    let caller = state
        .apps
        .get(&body.caller)
        .ok_or_else(|| AppError::bad_request("no such app opens windows on this server"))?;
    if !crate::apphost::proxy::may_open(&state, &user, &caller).await? {
        return Err(AppError::Forbidden(
            "you may not open the app that would open the windows",
        ));
    }
    if !access::app_access(&state.db, &user, &body.app)
        .await?
        .allowed
    {
        return Err(AppError::Forbidden("you may not open that app"));
    }
    // 403 rather than 401 for a wrong answer: the session is valid, and the
    // desktop signs out on any 401.
    if body.password.is_empty() {
        return Err(AppError::Forbidden("enter your current password"));
    }
    if !current_password(&state, &user, &body.password).await? {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.window_consent")
                .actor(&user)
                .denied()
                .detail("current password is incorrect"),
        )
        .await;
        return Err(AppError::Forbidden("current password is incorrect"));
    }
    if totp::is_enabled(&state.db, user.id).await? {
        let code = body.code.trim();
        if code.is_empty() || code.len() > 32 {
            return Err(AppError::Forbidden(
                "enter a 6-digit code or a recovery code",
            ));
        }
        if totp::verify_user_second_factor(&state.db, &state.secrets, user.id, code)
            .await?
            .is_none()
        {
            audit::record_with_events(
                &state.db,
                &state.events,
                AuditLog::new("auth.window_consent")
                    .actor(&user)
                    .denied()
                    .detail("invalid 6-digit code or recovery code"),
            )
            .await;
            return Err(AppError::Forbidden("invalid 6-digit code or recovery code"));
        }
    }
    sqlx::query(
        "INSERT OR IGNORE INTO window_consents (user_id, caller, app_id, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(&caller.app_id)
    .bind(&body.app)
    .bind(db::now_ms())
    .execute(&state.db)
    .await?;
    // Other open Profile pages of the account show it (session.changed).
    sessions_changed(&state, user.id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.window_consent")
            .actor(&user)
            .success()
            .detail(format!(
                "{} may open {} windows",
                app_label(&caller.app_id),
                app_label(&body.app)
            )),
    )
    .await;
    Ok(Json(window_consent_view(&state, &user).await?))
}

/// DELETE /api/auth/window-consents/{caller}/{app} — withdraw a consent;
/// the windows it allowed end at once.
async fn withdraw_window(
    State(state): State<AppState>,
    user: AuthUser,
    Path((caller, app)): Path<(String, String)>,
) -> AppResult<Json<serde_json::Value>> {
    sqlx::query("DELETE FROM window_consents WHERE user_id = ? AND caller = ? AND app_id = ?")
        .bind(user.id)
        .bind(&caller)
        .bind(&app)
        .execute(&state.db)
        .await?;
    let ended = auth::window::end_sessions(&state.db, user.id, &caller, &app).await?;
    sessions_changed(&state, user.id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.window_consent_withdraw")
            .actor(&user)
            .success()
            .detail(format!(
                "{} may no longer open {} windows ({ended} ended)",
                app_label(&caller),
                app_label(&app)
            )),
    )
    .await;
    Ok(Json(window_consent_view(&state, &user).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::{
        body::Body,
        http::{Method, Request},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn test_app() -> (tempfile::TempDir, axum::Router, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config::from_parts(
            None,
            crate::config::FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                docker_enabled: Some(false),
                setup_token_required: Some(false),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        cfg.secure_cookies = false;
        let state = AppState::new(cfg).await.unwrap();
        users::create(
            &state.db,
            &state.config,
            "alice",
            "Sup3r-Secret-1!",
            Role::Admin,
            Some("Alice"),
            Some(0),
        )
        .await
        .unwrap();
        let app = crate::api::router(state.clone());
        (dir, app, state)
    }

    async fn send_json(
        app: &axum::Router,
        method: Method,
        uri: &str,
        body: Option<serde_json::Value>,
        cookie: Option<&str>,
        csrf: Option<&str>,
    ) -> (StatusCode, HeaderMap, serde_json::Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        if let Some(t) = csrf {
            req = req.header("x-csrf-token", t);
        }
        let body = if let Some(b) = body {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        } else {
            Body::empty()
        };
        let mut request = req.body(body).unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                54321,
            ))));
        let resp = app.clone().oneshot(request).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, headers, json)
    }

    fn extract_cookie(headers: &HeaderMap) -> String {
        headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn full_2fa_http_flow() {
        let (_dir, app, _state) = test_app().await;

        // 1. Password login before 2FA is enabled.
        let (st, hdrs, body) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let cookie = extract_cookie(&hdrs);
        let csrf = body["csrfToken"].as_str().unwrap().to_string();

        // 2. Enroll 2FA (setup + confirm).
        let (st, _, setup) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/setup",
            None,
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let secret = setup["secret"].as_str().unwrap();
        assert!(setup["qrSvg"].as_str().unwrap().contains("<svg"));

        let secret_bytes = totp::base32_decode(secret).unwrap();
        let step = (db::now_secs() as u64) / 30;
        let code = totp::code_for_step(&secret_bytes, step);

        let (st, _, confirm) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/confirm",
            Some(serde_json::json!({"code": code, "password": "Sup3r-Secret-1!"})),
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let recovery_code = confirm["recoveryCodes"][0].as_str().unwrap().to_string();

        // 3. New login now requires 2FA challenge.
        let (st, hdrs2, chal) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(chal["twoFactorRequired"], true);
        assert!(hdrs2.get(header::SET_COOKIE).is_none());
        let challenge_token = chal["challengeToken"].as_str().unwrap();

        // Wrong code rejected.
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/login/2fa",
            Some(serde_json::json!({"challengeToken": challenge_token, "code": "000000"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // Recovery code succeeds and issues a valid session cookie.
        let (st, hdrs3, login2) = send_json(
            &app,
            Method::POST,
            "/api/auth/login/2fa",
            Some(serde_json::json!({"challengeToken": challenge_token, "code": recovery_code})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(login2["user"]["twoFactorEnabled"], true);
        let cookie2 = extract_cookie(&hdrs3);
        let csrf2 = login2["csrfToken"].as_str().unwrap().to_string();

        // New session from 2FA works on /api/auth/me.
        let (st, _, me) = send_json(
            &app,
            Method::GET,
            "/api/auth/me",
            None,
            Some(&cookie2),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me["user"]["username"], "alice");
        assert!(!csrf2.is_empty());
    }

    #[tokio::test]
    async fn mandatory_2fa_policy_blocks_api_until_enrolled() {
        let (_dir, app, state) = test_app().await;
        users::create(
            &state.db,
            &state.config,
            "bob",
            "Sup3r-Secret-2!",
            Role::User,
            Some("Bob"),
            Some(0),
        )
        .await
        .unwrap();

        // Admin logs in without 2FA and tries to enforce 2FA -> rejected so admin cannot lock out.
        let (st, hdrs, body) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let admin_cookie = extract_cookie(&hdrs);
        let admin_csrf = body["csrfToken"].as_str().unwrap().to_string();

        let (st, _, _) = send_json(
            &app,
            Method::PATCH,
            "/api/settings",
            Some(serde_json::json!({"requireTwoFactor": "all"})),
            Some(&admin_cookie),
            Some(&admin_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Admin enrolls 2FA first.
        let (st, _, setup) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/setup",
            None,
            Some(&admin_cookie),
            Some(&admin_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let secret_bytes = totp::base32_decode(setup["secret"].as_str().unwrap()).unwrap();
        let code = totp::code_for_step(&secret_bytes, (db::now_secs() as u64) / 30);
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/confirm",
            Some(serde_json::json!({"code": code, "password": "Sup3r-Secret-1!"})),
            Some(&admin_cookie),
            Some(&admin_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Now admin can enable mandatory 2FA for all accounts.
        let (st, _, settings_resp) = send_json(
            &app,
            Method::PATCH,
            "/api/settings",
            Some(serde_json::json!({"requireTwoFactor": "all"})),
            Some(&admin_cookie),
            Some(&admin_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(settings_resp["requireTwoFactor"], "all");

        // Admin cannot self-disable 2FA while policy requires it.
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/disable",
            Some(serde_json::json!({"password": "Sup3r-Secret-1!", "code": "000000"})),
            Some(&admin_cookie),
            Some(&admin_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Bob signs in without 2FA -> /api/auth/me reports mustSetupTwoFactor = true,
        // and non-enrollment endpoints (e.g. /api/files) are blocked with 403.
        let (st, bhdrs, bbody) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "bob", "password": "Sup3r-Secret-2!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let bob_cookie = extract_cookie(&bhdrs);
        let bob_csrf = bbody["csrfToken"].as_str().unwrap().to_string();

        let (st, _, me) = send_json(
            &app,
            Method::GET,
            "/api/auth/me",
            None,
            Some(&bob_cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me["mustSetupTwoFactor"], true);
        assert_eq!(me["requireTwoFactor"], "all");

        let (st, _, _) = send_json(
            &app,
            Method::GET,
            "/api/files",
            None,
            Some(&bob_cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Bob completes 2FA enrollment -> access is unlocked.
        let (st, _, bsetup) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/setup",
            None,
            Some(&bob_cookie),
            Some(&bob_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let bbytes = totp::base32_decode(bsetup["secret"].as_str().unwrap()).unwrap();
        let bcode = totp::code_for_step(&bbytes, (db::now_secs() as u64) / 30);
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/confirm",
            Some(serde_json::json!({"code": bcode, "password": "Sup3r-Secret-2!"})),
            Some(&bob_cookie),
            Some(&bob_csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _, me2) = send_json(
            &app,
            Method::GET,
            "/api/auth/me",
            None,
            Some(&bob_cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me2["mustSetupTwoFactor"], false);

        let (st, _, _) = send_json(
            &app,
            Method::GET,
            "/api/files",
            None,
            Some(&bob_cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    /// Alice's session cookie and CSRF token.
    async fn alice_session(app: &axum::Router) -> (String, String) {
        let (st, hdrs, body) = send_json(
            app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let csrf = body["csrfToken"].as_str().unwrap().to_string();
        (extract_cookie(&hdrs), csrf)
    }

    async fn two_factor_enabled(app: &axum::Router, cookie: &str) -> bool {
        let (st, _, status) =
            send_json(app, Method::GET, "/api/auth/2fa", None, Some(cookie), None).await;
        assert_eq!(st, StatusCode::OK);
        status["enabled"].as_bool().unwrap()
    }

    /// Audit: src/api/auth.rs:two_factor_setup:session-only-enrollment (B2)
    /// Turning on 2FA asks for the current password, so a stolen session
    /// cannot put the thief's authenticator on the account.
    #[tokio::test]
    async fn enrolling_2fa_needs_the_current_password() {
        let (_dir, app, _state) = test_app().await;
        let (cookie, csrf) = alice_session(&app).await;
        let (st, _, setup) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/setup",
            None,
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let secret = totp::base32_decode(setup["secret"].as_str().unwrap()).unwrap();
        let code = totp::code_for_step(&secret, (db::now_secs() as u64) / 30);

        // The session alone, then a wrong password: refused, nothing enabled.
        for body in [
            serde_json::json!({"code": code}),
            serde_json::json!({"code": code, "password": ""}),
            serde_json::json!({"code": code, "password": "not-the-password"}),
        ] {
            let (st, _, answer) = send_json(
                &app,
                Method::POST,
                "/api/auth/2fa/confirm",
                Some(body.clone()),
                Some(&cookie),
                Some(&csrf),
            )
            .await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{body} -> {answer}");
            assert!(answer.get("recoveryCodes").is_none());
            assert!(!two_factor_enabled(&app, &cookie).await, "{body}");
        }

        // With the password, the same code turns 2FA on.
        let (st, _, answer) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/confirm",
            Some(serde_json::json!({"code": code, "password": "Sup3r-Secret-1!"})),
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{answer}");
        assert_eq!(
            answer["recoveryCodes"].as_array().unwrap().len(),
            totp::RECOVERY_CODE_COUNT
        );
        assert!(two_factor_enabled(&app, &cookie).await);
    }

    /// Audit: src/api/auth.rs:two_factor_regenerate:password-only (B1)
    /// New recovery codes take a second factor (a 6-digit code or an unused
    /// recovery code), and the old codes stop working at once.
    #[tokio::test]
    async fn new_recovery_codes_need_the_second_factor() {
        let (_dir, app, _state) = test_app().await;
        let (cookie, csrf) = alice_session(&app).await;
        let (_, _, setup) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/setup",
            None,
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        let secret = totp::base32_decode(setup["secret"].as_str().unwrap()).unwrap();
        let step = (db::now_secs() as u64) / 30;
        let (st, _, confirm) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/confirm",
            Some(serde_json::json!({
                "code": totp::code_for_step(&secret, step),
                "password": "Sup3r-Secret-1!",
            })),
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{confirm}");
        let first: Vec<String> = serde_json::from_value(confirm["recoveryCodes"].clone()).unwrap();
        let regenerate = |body: serde_json::Value| {
            let (app, cookie, csrf) = (&app, &cookie, &csrf);
            async move {
                send_json(
                    app,
                    Method::POST,
                    "/api/auth/2fa/recovery-codes",
                    Some(body),
                    Some(cookie),
                    Some(csrf),
                )
                .await
            }
        };
        let remaining = || async {
            let (_, _, status) = send_json(
                &app,
                Method::GET,
                "/api/auth/2fa",
                None,
                Some(&cookie),
                None,
            )
            .await;
            status["recoveryCodesRemaining"].as_u64().unwrap() as usize
        };

        // The password alone, or with a wrong code: 403, the codes stay.
        for body in [
            serde_json::json!({"password": "Sup3r-Secret-1!"}),
            serde_json::json!({"password": "Sup3r-Secret-1!", "code": ""}),
            serde_json::json!({"password": "Sup3r-Secret-1!", "code": "ZZZZ-ZZZZ"}),
        ] {
            let (st, _, answer) = regenerate(body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{body} -> {answer}");
            assert!(answer.get("recoveryCodes").is_none());
            assert_eq!(remaining().await, totp::RECOVERY_CODE_COUNT, "{body}");
        }
        // A wrong password with a good code: refused, and the code is
        // still unused.
        let (st, _, _) =
            regenerate(serde_json::json!({"password": "nope", "code": first[0]})).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(remaining().await, totp::RECOVERY_CODE_COUNT);

        // With a 6-digit code: new codes.
        let next = totp::code_for_step(&secret, (db::now_secs() as u64) / 30 + 1);
        let (st, _, answer) =
            regenerate(serde_json::json!({"password": "Sup3r-Secret-1!", "code": next})).await;
        assert_eq!(st, StatusCode::OK, "{answer}");
        let second: Vec<String> = serde_json::from_value(answer["recoveryCodes"].clone()).unwrap();
        assert_eq!(second.len(), totp::RECOVERY_CODE_COUNT);

        // An old code no longer makes new ones…
        let (st, _, _) =
            regenerate(serde_json::json!({"password": "Sup3r-Secret-1!", "code": first[0]})).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        // …while a new recovery code does, and replaces the second set.
        let (st, _, answer) =
            regenerate(serde_json::json!({"password": "Sup3r-Secret-1!", "code": second[0]})).await;
        assert_eq!(st, StatusCode::OK, "{answer}");
        let third: Vec<String> = serde_json::from_value(answer["recoveryCodes"].clone()).unwrap();

        // Signing in: old codes of either set answer 401, a current one 200.
        let (st, _, chal) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let token = chal["challengeToken"].as_str().unwrap();
        for old in [&first[1], &second[1]] {
            let (st, _, _) = send_json(
                &app,
                Method::POST,
                "/api/auth/login/2fa",
                Some(serde_json::json!({"challengeToken": token, "code": old})),
                None,
                None,
            )
            .await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "old code {old}");
        }
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/login/2fa",
            Some(serde_json::json!({"challengeToken": token, "code": third[0]})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    #[test]
    fn setup_token_hash_is_not_reversible() {
        let token = "rast_setup_abcdef";
        let hash = hex::encode(Sha256::digest(token.as_bytes()));
        assert_eq!(hash.len(), 64);
        assert!(!hash.contains(token));
    }
}
