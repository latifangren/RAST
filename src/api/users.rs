//! User administration endpoints (admin only).

use axum::{
    extract::{Path, Query, State},
    routing::{get, patch, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, Role},
    db,
    error::{AppError, AppResult},
    state::AppState,
    users::{self, InitialAccess, UserDto},
};

use super::groups::{self, AppRuleInput, FolderRuleInput};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/users", get(list_users).post(create_user))
        .route(
            "/api/users/{id}",
            patch(update_user).delete(deactivate_user),
        )
        .route("/api/users/{id}/password", post(admin_set_password))
        .route(
            "/api/users/{id}/2fa",
            axum::routing::delete(admin_reset_2fa),
        )
        .route(
            "/api/users/{id}/sessions",
            get(user_sessions).delete(revoke_user_sessions),
        )
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    #[serde(rename = "perPage")]
    pub per_page_camel: Option<i64>,
    pub q: Option<String>,
    /// `all` (default), `active` or `inactive`.
    pub active: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPage {
    pub items: Vec<UserDto>,
    pub page: i64,
    pub per_page: i64,
    pub total: i64,
}

/// GET /api/users
pub async fn list_users(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<UserPage>> {
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.or(q.per_page_camel).unwrap_or(25).clamp(1, 100);
    let (rows, total) = users::list_filtered(
        &state.db,
        q.q.as_deref(),
        users::ActiveFilter::parse(q.active.as_deref()),
        page,
        per_page,
    )
    .await?;
    let mut items: Vec<UserDto> = rows.into_iter().map(UserDto::from).collect();
    attach_groups(&state.db, &mut items).await?;
    Ok(Json(UserPage {
        items,
        page,
        per_page,
        total,
    }))
}

/// Fill group memberships (one batched query) for user rows.
async fn attach_groups(pool: &sqlx::SqlitePool, items: &mut [UserDto]) -> AppResult<()> {
    let ids: Vec<i64> = items.iter().map(|user| user.id).collect();
    let mut groups = crate::access::group_refs_for_users(pool, &ids).await?;
    for item in items.iter_mut() {
        if let Some(list) = groups.remove(&item.id) {
            item.group_ids = list.iter().map(|group| group.id).collect();
            item.groups = list;
        }
    }
    Ok(())
}

/// POST /api/users
/// Body of `POST /api/users`. Everything after the password is optional and
/// is saved in the same transaction as the account.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub quota_bytes: Option<i64>,
    /// Defaults to true.
    #[serde(default)]
    pub active: Option<bool>,
    /// Defaults to false.
    #[serde(default)]
    pub must_change_password: Option<bool>,
    #[serde(default)]
    pub group_ids: Vec<i64>,
    #[serde(default)]
    pub folder_rules: Vec<FolderRuleInput>,
    #[serde(default)]
    pub app_rules: Vec<AppRuleInput>,
}

/// POST /api/users — create an account, optionally with its groups and
/// direct shared-folder and application rules.
pub async fn create_user(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<CreateUserRequest>,
) -> AppResult<Json<UserDto>> {
    let role = match body.role.as_deref() {
        None | Some("user") => Role::User,
        Some("admin") => Role::Admin,
        Some(other) => {
            return Err(AppError::bad_request(format!(
                "invalid role {other:?}; expected admin or user"
            )))
        }
    };
    // Validate the whole selection before anything is written.
    let group_ids = groups::validate_group_ids(&state.db, &body.group_ids).await?;
    let folder_rules = groups::validate_folder_rules(&state.db, &body.folder_rules).await?;
    let app_rules = groups::validate_app_rules(&body.app_rules)?;
    let initial = InitialAccess {
        active: body.active.unwrap_or(true),
        must_change_password: body.must_change_password.unwrap_or(false),
        group_ids: group_ids.clone(),
        folder_rules: folder_rules
            .iter()
            .map(|r| (r.share_id.clone(), r.rule.clone()))
            .collect(),
        app_rules: app_rules
            .iter()
            .map(|r| (r.app_id.clone(), r.rule.clone()))
            .collect(),
    };
    let user = users::create_with_access(
        &state.db,
        &state.config,
        &body.username,
        &body.password,
        role,
        body.display_name.as_deref(),
        body.quota_bytes,
        &initial,
    )
    .await?;
    if !group_ids.is_empty() || !folder_rules.is_empty() || !app_rules.is_empty() {
        crate::access::bump_generation();
    }
    state.events.publish_admin(
        "user.changed",
        serde_json::json!({"userId": user.id, "event": "created"}),
    );
    state.events.publish_user(
        "user.changed",
        user.id,
        serde_json::json!({"userId": user.id, "event": "created"}),
    );
    for group_id in &group_ids {
        groups::publish_group_changed(&state, "membership_updated", *group_id);
    }
    let group_names = crate::access::group_refs_for_user(&state.db, user.id)
        .await
        .map(|refs| {
            refs.into_iter()
                .map(|g| g.name)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let mut detail = format!(
        "role={}, quota={}, active={}, mustChangePassword={}, groups=[{}]",
        user.role,
        user.quota_bytes,
        user.active,
        user.must_change_password,
        if group_names.is_empty() {
            "none"
        } else {
            group_names.as_str()
        },
    );
    if !folder_rules.is_empty() || !app_rules.is_empty() {
        detail.push_str(", rules: ");
        detail.push_str(&groups::describe_rules(&folder_rules, &app_rules));
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("user.create")
            .actor(&admin.0)
            .object("user", user.id.to_string())
            .path(&user.username)
            .success()
            .detail(groups::truncate_detail(&detail)),
    )
    .await;
    Ok(Json(UserDto::from(user)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUserRequest {
    pub display_name: Option<String>,
    pub role: Option<String>,
    pub active: Option<bool>,
    pub quota_bytes: Option<i64>,
    pub must_change_password: Option<bool>,
}

/// PATCH /api/users/{id}
pub async fn update_user(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateUserRequest>,
) -> AppResult<Json<UserDto>> {
    let role = match body.role.as_deref() {
        None => None,
        Some("admin") => Some(Role::Admin),
        Some("user") => Some(Role::User),
        Some(other) => {
            return Err(AppError::bad_request(format!(
                "invalid role {other:?}; expected admin or user"
            )))
        }
    };
    if body.active == Some(false) && id == admin.0.id {
        return Err(AppError::bad_request(
            "you cannot deactivate your own account",
        ));
    }
    if role == Some(Role::User) && id == admin.0.id {
        return Err(AppError::bad_request("you cannot demote your own account"));
    }
    let updated = users::update(
        &state.db,
        id,
        body.display_name.as_deref(),
        role,
        body.active,
        body.quota_bytes,
        body.must_change_password,
    )
    .await?;
    if !updated.active || updated.role != Role::Admin {
        // Root shells are for administrators only.
        crate::terminal::end_shells_of(id).await;
    }
    if !updated.active || updated.role == Role::Admin {
        // Sandbox shells are for everyone else (administrators get root).
        crate::sandbox::end_shells_of(&state.config, id).await;
    }
    if !updated.active || updated.role != Role::Admin {
        // Studio projects run only for active administrators.
        crate::studio::end_projects_of(&state, id).await;
    }
    state.events.publish_admin(
        "user.changed",
        serde_json::json!({"userId": id, "event": "updated"}),
    );
    state.events.publish_user(
        "user.changed",
        id,
        serde_json::json!({"userId": id, "event": "updated"}),
    );
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("user.update")
            .actor(&admin.0)
            .object("user", id.to_string())
            .path(&updated.username)
            .success()
            .detail(format!(
                "role={}, active={}, quota={}",
                updated.role, updated.active, updated.quota_bytes
            )),
    )
    .await;
    Ok(Json(UserDto::from(updated)))
}

/// DELETE /api/users/{id} — deactivates the account, never deletes data.
pub async fn deactivate_user(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    if id == admin.0.id {
        return Err(AppError::bad_request(
            "you cannot deactivate your own account",
        ));
    }
    let target = users::find_by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    users::deactivate(&state.db, id).await?;
    crate::terminal::end_shells_of(id).await;
    crate::sandbox::end_shells_of(&state.config, id).await;
    crate::studio::end_projects_of(&state, id).await;
    state.events.publish_admin(
        "user.changed",
        serde_json::json!({"userId": id, "event": "deactivated"}),
    );
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("user.deactivate")
            .actor(&admin.0)
            .object("user", id.to_string())
            .path(&target.username)
            .success(),
    )
    .await;
    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "account deactivated; data has been preserved"
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminPasswordRequest {
    pub password: String,
    #[serde(default)]
    pub must_change_password: Option<bool>,
}

/// POST /api/users/{id}/password
pub async fn admin_set_password(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<i64>,
    Json(body): Json<AdminPasswordRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let target = users::find_by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    users::set_password(
        &state.db,
        id,
        &body.password,
        body.must_change_password.unwrap_or(true),
        None,
    )
    .await?;
    crate::api::auth::sessions_changed(&state, id);
    crate::api::auth::account_noted(&state, id, "password", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("user.password_reset")
            .actor(&admin.0)
            .object("user", id.to_string())
            .path(&target.username)
            .success(),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true})))
}

/// GET /api/users/{id}/sessions
pub async fn user_sessions(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    let rows = sqlx::query(
        "SELECT id, ip, user_agent, created_at, last_seen_at, expires_at
         FROM sessions WHERE user_id = ? AND revoked_at IS NULL AND expires_at > ?
         ORDER BY last_seen_at DESC",
    )
    .bind(id)
    .bind(db::now_ms())
    .fetch_all(&state.db)
    .await?;
    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.get::<String, _>("id"),
                "ip": r.get::<String, _>("ip"),
                "userAgent": r.get::<String, _>("user_agent"),
                "createdAt": r.get::<i64, _>("created_at"),
                "lastSeenAt": r.get::<i64, _>("last_seen_at"),
                "expiresAt": r.get::<i64, _>("expires_at"),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({"items": items})))
}

/// DELETE /api/users/{id}/sessions
pub async fn revoke_user_sessions(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    let target = users::find_by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    let n = crate::auth::session::revoke_all_for_user(&state.db, id, None).await?;
    crate::api::auth::sessions_changed(&state, id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("user.sessions_revoke")
            .actor(&admin.0)
            .object("user", id.to_string())
            .path(&target.username)
            .success()
            .detail(format!("{n} sessions revoked")),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true, "revoked": n})))
}

/// DELETE /api/users/{id}/2fa — administrator disables 2FA for a locked-out user.
pub async fn admin_reset_2fa(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    let target = users::find_by_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    let removed = crate::auth::totp::disable(&state.db, id).await?;
    crate::api::auth::account_noted(&state, id, "2fa_reset", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("user.2fa_reset")
            .actor(&admin.0)
            .object("user", id.to_string())
            .success()
            .detail(format!("reset 2FA for {}", target.username)),
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true, "removed": removed })))
}
