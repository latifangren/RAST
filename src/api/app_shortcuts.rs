//! Registration-only WebUI bookmarks. Deliberately independent of adoption:
//! no Compose reader/renderer, host-storage helper, Docker client or job queue.

use axum::{
    extract::{Path, State},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, ClientIp},
    db,
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/app-shortcuts", get(list).post(register))
        .route(
            "/api/admin/app-shortcuts/{id}",
            axum::routing::delete(remove),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegisterBody {
    name: String,
    #[serde(default)]
    icon_url: String,
    url: String,
    /// A hint for existing Docker inventory status, never an ownership claim.
    #[serde(default)]
    container_ref: String,
}

fn http_url(value: &str, optional: bool) -> AppResult<String> {
    if optional && value.is_empty() {
        return Ok(String::new());
    }
    if value.len() > 2048 || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AppError::bad_request("invalid shortcut URL"));
    }
    let url = url::Url::parse(value)
        .map_err(|_| AppError::bad_request("shortcut URL must be an absolute HTTP(S) URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
    {
        return Err(AppError::bad_request(
            "shortcut URL must be HTTP(S) without credentials",
        ));
    }
    Ok(url.into())
}

impl RegisterBody {
    fn validate(mut self) -> AppResult<Self> {
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() || self.name.len() > 128 || self.name.chars().any(char::is_control)
        {
            return Err(AppError::bad_request(
                "shortcut name must be 1-128 bytes without controls",
            ));
        }
        self.url = http_url(&self.url, false)?;
        self.icon_url = http_url(&self.icon_url, true)?;
        if self.container_ref.len() > 128
            || !self
                .container_ref
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(AppError::bad_request("invalid container reference"));
        }
        Ok(self)
    }
}

async fn list(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    let rows = sqlx::query("SELECT id, name, icon_url, url, container_ref, created_at FROM app_shortcuts ORDER BY created_at, id")
        .fetch_all(&state.db)
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<String, _>("id"),
                "name": r.get::<String, _>("name"),
                "iconUrl": r.get::<String, _>("icon_url"),
                "url": r.get::<String, _>("url"),
                "containerRef": r.get::<String, _>("container_ref"),
                "createdAt": r.get::<i64, _>("created_at"),
            })
        })
        .collect();
    Ok(Json(json!({"items": items})))
}

async fn register(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<RegisterBody>,
) -> AppResult<Json<Value>> {
    let body = body.validate()?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_ms();
    let result = sqlx::query("INSERT INTO app_shortcuts (id, name, icon_url, url, container_ref, created_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&id).bind(&body.name).bind(&body.icon_url).bind(&body.url)
        .bind(&body.container_ref).bind(now).execute(&state.db).await;
    match result {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AppError::conflict("a shortcut for this URL already exists"));
        }
        other => {
            other?;
        }
    }
    // Do not log URLs: their query strings could contain private information.
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("app_shortcut.register")
            .actor(&admin.0)
            .object("app_shortcut", &id)
            .success()
            .ip(ip.as_string()),
    )
    .await;
    state
        .events
        .publish_admin("app-shortcut.changed", json!({"id": id}));
    Ok(Json(json!({"id": id})))
}

async fn remove(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    if sqlx::query("DELETE FROM app_shortcuts WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await?
        .rows_affected()
        == 0
    {
        return Err(AppError::NotFound("shortcut not found"));
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("app_shortcut.remove")
            .actor(&admin.0)
            .object("app_shortcut", &id)
            .success()
            .ip(ip.as_string()),
    )
    .await;
    state
        .events
        .publish_admin("app-shortcut.changed", json!({"id": id}));
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_urls_are_links_not_scripts_or_credentials() {
        for value in [
            "javascript:alert(1)",
            "data:image/svg+xml,test",
            "file:///etc/passwd",
            "//host:8000",
            "http://u:p@host/",
            "https://u@host/",
            "http://host:0/",
            "http://host/\npath",
            "http://host/a b",
        ] {
            assert!(http_url(value, false).is_err(), "{value}");
        }
        assert_eq!(
            http_url("http://192.0.2.1:5244", false).unwrap(),
            "http://192.0.2.1:5244/"
        );
        assert!(http_url("https://[::1]:8443/ui?q=1#tab", false).is_ok());
        assert!(http_url("", false).is_err());
        assert_eq!(http_url("", true).unwrap(), "");
    }

    #[test]
    fn registration_rejects_compose_and_mount_fields() {
        for field in [
            "composeYaml",
            "projectName",
            "volumes",
            "managedMounts",
            "approveOverrides",
            "adoptedFromCasaos",
        ] {
            let mut value = json!({"name":"Alist", "url":"http://192.0.2.1:5244", "containerRef":"missing-container"});
            value[field] = json!({});
            assert!(
                serde_json::from_value::<RegisterBody>(value).is_err(),
                "{field}"
            );
        }
        for reference in ["/host", "../container", "$(id)", "container\nname"] {
            let body: RegisterBody = serde_json::from_value(
                json!({"name":"App", "url":"http://localhost:8000", "containerRef": reference}),
            )
            .unwrap();
            assert!(body.validate().is_err());
        }
    }
}
