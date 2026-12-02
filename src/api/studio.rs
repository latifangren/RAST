//! HTTP API for Sandbox Studio (`/api/studio/*`) and deployed apps (`/app/{slug}`).

use axum::{
    extract::{Path, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::{self, session, AuthUser},
    db::now_ms,
    error::{AppError, AppResult},
    state::AppState,
    studio::{
        self, build_view, clean_rel_dir, clean_slug, create_project, detect_project,
        get_project_by_slug, list_projects, owned_project, package, resolve_project_dir, serve,
        validate_mode, validate_visibility, CreateProjectInput,
    },
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/studio/projects", get(list).post(create))
        .route(
            "/api/studio/projects/{id}",
            get(get_one).patch(update).delete(remove),
        )
        .route("/api/studio/projects/{id}/start", post(start))
        .route("/api/studio/projects/{id}/stop", post(stop))
        .route("/api/studio/projects/{id}/logs", get(logs))
        .route("/api/studio/projects/{id}/deploy", post(deploy))
        .route("/api/studio/projects/{id}/undeploy", post(undeploy))
        .route("/api/studio/projects/{id}/package", post(package_app))
        .route("/api/studio/projects/{id}/preview", any(preview_root))
        .route(
            "/api/studio/projects/{id}/preview/",
            any(preview_root_slash),
        )
        .route(
            "/api/studio/projects/{id}/preview/{*path}",
            any(preview_sub),
        )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/app/{slug}", any(deployed_redirect))
        .route("/app/{slug}/", any(deployed_root))
        .route("/app/{slug}/{*path}", any(deployed_sub))
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let projects = list_projects(&state.db, &user).await?;
    let mut items = Vec::with_capacity(projects.len());
    for p in projects {
        items.push(build_view(&state, p).await);
    }
    Ok(Json(json!({ "items": items })))
}

async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    Json(input): Json<CreateProjectInput>,
) -> AppResult<Json<Value>> {
    let project = create_project(&state, &user, input).await?;
    studio::changed(&state, &project, "created");
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view })))
}

async fn get_one(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    name: Option<String>,
    slug: Option<String>,
    mode: Option<String>,
    command: Option<String>,
    port: Option<Option<u16>>,
    public_dir: Option<String>,
    visibility: Option<String>,
}

async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<UpdateInput>,
) -> AppResult<Json<Value>> {
    let mut project = owned_project(&state.db, &user, &id).await?;
    if let Some(name) = input.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 80 {
            return Err(AppError::bad_request(
                "project name must be 1-80 characters",
            ));
        }
        project.name = trimmed.to_string();
    }
    if let Some(slug_raw) = input.slug {
        let slug = clean_slug(&slug_raw)?;
        if slug != project.slug {
            if get_project_by_slug(&state.db, &slug).await?.is_some() {
                return Err(AppError::conflict(format!(
                    "a project with slug '{slug}' already exists"
                )));
            }
            project.slug = slug;
        }
    }
    if let Some(mode) = input.mode {
        project.mode = validate_mode(&mode)?.into();
    }
    if let Some(command) = input.command {
        project.command = command.trim().to_string();
    }
    if let Some(port_opt) = input.port {
        if let Some(p) = port_opt {
            if p < 1024 {
                return Err(AppError::bad_request("port must be >= 1024"));
            }
        }
        project.port = port_opt;
    }
    if let Some(public_dir) = input.public_dir {
        project.public_dir = clean_rel_dir(&public_dir)?;
    }
    if let Some(vis) = input.visibility {
        project.visibility = validate_visibility(&vis)?.into();
    }
    project.updated_at = now_ms();
    sqlx::query(
        "UPDATE sandbox_projects
         SET name = ?, slug = ?, mode = ?, command = ?, port = ?, public_dir = ?, visibility = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&project.name)
    .bind(&project.slug)
    .bind(&project.mode)
    .bind(&project.command)
    .bind(project.port.map(|p| p as i64))
    .bind(&project.public_dir)
    .bind(&project.visibility)
    .bind(project.updated_at)
    .bind(&project.id)
    .execute(&state.db)
    .await?;

    studio::changed(&state, &project, "updated");
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view })))
}

async fn remove(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    state.studio.stop(&project.id).await;
    sqlx::query("DELETE FROM sandbox_projects WHERE id = ?")
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    studio::changed(&state, &project, "deleted");
    Ok(Json(json!({ "deleted": true })))
}

async fn start(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let dir = resolve_project_dir(&state, &project).await?;
    let detected = detect_project(&dir);
    let port = state
        .studio
        .start(
            &state.config,
            &project,
            &dir,
            &detected,
            studio::notifier(&state, &project),
        )
        .await?;
    studio::changed(&state, &project, "started");
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view, "port": port })))
}

async fn stop(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    state.studio.stop(&project.id).await;
    studio::changed(&state, &project, "stopped");
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view })))
}

async fn logs(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let lines = state.studio.logs(&project.id);
    Ok(Json(json!({ "lines": lines })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeployInput {
    visibility: Option<String>,
    slug: Option<String>,
}

async fn deploy(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    body: Option<Json<DeployInput>>,
) -> AppResult<Json<Value>> {
    let mut project = owned_project(&state.db, &user, &id).await?;
    if let Some(Json(inp)) = body {
        if let Some(vis) = inp.visibility {
            project.visibility = validate_visibility(&vis)?.into();
        }
        if let Some(slug_raw) = inp.slug {
            let slug = clean_slug(&slug_raw)?;
            if slug != project.slug {
                if get_project_by_slug(&state.db, &slug).await?.is_some() {
                    return Err(AppError::conflict(format!(
                        "a project with slug '{slug}' already exists"
                    )));
                }
                project.slug = slug;
            }
        }
    }
    let dir = resolve_project_dir(&state, &project).await?;
    let detected = detect_project(&dir);
    let effective_mode = if project.mode == "auto" {
        detected.mode.as_str()
    } else {
        project.mode.as_str()
    };
    // Ensure server-mode projects are running when deployed.
    if effective_mode == "server" && state.studio.active_port(&project.id).is_none() {
        let _ = state
            .studio
            .start(
                &state.config,
                &project,
                &dir,
                &detected,
                studio::notifier(&state, &project),
            )
            .await?;
    }
    let now = now_ms();
    project.deployed = true;
    project.deployed_at = Some(now);
    project.updated_at = now;
    sqlx::query(
        "UPDATE sandbox_projects SET slug = ?, visibility = ?, deployed = 1, deployed_at = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&project.slug)
    .bind(&project.visibility)
    .bind(now)
    .bind(now)
    .bind(&project.id)
    .execute(&state.db)
    .await?;

    studio::changed(&state, &project, "updated");
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view })))
}

async fn undeploy(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let mut project = owned_project(&state.db, &user, &id).await?;
    let now = now_ms();
    project.deployed = false;
    project.updated_at = now;
    sqlx::query("UPDATE sandbox_projects SET deployed = 0, updated_at = ? WHERE id = ?")
        .bind(now)
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    studio::changed(&state, &project, "undeployed");
    let view = build_view(&state, project).await;
    Ok(Json(json!({ "project": view })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageInput {
    version: Option<String>,
}

async fn package_app(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    body: Option<Json<PackageInput>>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let ver = body.and_then(|Json(b)| b.version);
    let result = package::package_as_rast_app(&state, &user, &project, ver.as_deref()).await?;
    let _ = crate::notifications::create(
        &state.db,
        &state.events,
        user.id,
        crate::notifications::NewNotification::new(
            "studio",
            "Sandbox Studio",
            "success",
            format!("Packaged {} as RAST app", project.name),
        )
        .action("studio", None),
    )
    .await;
    let refreshed = owned_project(&state.db, &user, &id).await?;
    studio::changed(&state, &refreshed, "packaged");
    let view = build_view(&state, refreshed).await;
    Ok(Json(json!({ "package": result, "project": view })))
}

// ---------------------------------------------------------------- Preview routes (auth)

async fn preview_root(Path(id): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/api/studio/projects/{id}/preview/"))
}

async fn preview_root_slash(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, &user, &id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/preview/");
    serve::serve_project_request(&state, &project, "", request, &base).await
}

async fn preview_sub(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, &user, &id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/preview/");
    serve::serve_project_request(&state, &project, &path, request, &base).await
}

// ---------------------------------------------------------------- Public /app/<slug> routes

async fn deployed_redirect(Path(slug): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/app/{slug}/"))
}

async fn deployed_root(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    request: Request,
) -> Response {
    handle_deployed(&state, &slug, "", request).await
}

async fn deployed_sub(
    State(state): State<AppState>,
    Path((slug, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    handle_deployed(&state, &slug, &path, request).await
}

fn not_deployed() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!doctype html><meta charset=utf-8><title>Not deployed</title>\
         <style>body{font:15px/1.6 system-ui;background:#0e1217;color:#e5ebf3;display:grid;place-items:center;min-height:100vh;margin:0}</style>\
         <div><h2>404 — App not found</h2><p>No deployed app is published at this address.</p></div>",
    )
        .into_response()
}

async fn handle_deployed(
    state: &AppState,
    slug: &str,
    subpath: &str,
    request: Request,
) -> Response {
    let project = match get_project_by_slug(&state.db, slug).await {
        Ok(Some(p)) if p.deployed => p,
        Ok(_) => return not_deployed(),
        Err(e) => return e.into_response(),
    };
    // Served only while its owner is an active administrator (a demoted or
    // deactivated owner's projects are stopped and undeployed; this covers
    // rights lost any other way too).
    match studio::owner_may_run(&state.db, project.owner_id).await {
        Ok(true) => {}
        Ok(false) => return not_deployed(),
        Err(e) => return e.into_response(),
    }

    if project.visibility != "public" {
        let session_user = current_session_user(state, request.headers()).await;
        match (project.visibility.as_str(), session_user) {
            ("auth", Some(_)) => {}
            ("private", Some((uid, is_admin))) if uid == project.owner_id || is_admin => {}
            (_, None) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><meta charset=utf-8><title>Sign in required</title>\
                     <style>body{font:15px/1.6 system-ui;background:#0e1217;color:#e5ebf3;display:grid;place-items:center;min-height:100vh;margin:0}a{color:#58a6ff}</style>\
                     <div><h2>Sign in required</h2><p>This RAST app requires an authenticated account. <a href=\"/\">Sign in to RAST</a>.</p></div>",
                )
                    .into_response();
            }
            _ => {
                return (
                    StatusCode::FORBIDDEN,
                    "access restricted to the project owner",
                )
                    .into_response();
            }
        }
    }

    let base = format!("/app/{slug}/");
    serve::serve_project_request(state, &project, subpath, request, &base).await
}

async fn current_session_user(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Option<(i64, bool)> {
    let token = auth::cookie_value(headers, session::SESSION_COOKIE)?;
    let record = session::validate(&state.db, &token, state.config.session_ttl_hours)
        .await
        .ok()??;
    // An app window's session reaches its own app's routes only.
    if record.window.is_some() {
        return None;
    }
    let row = sqlx::query("SELECT id, role, active FROM users WHERE id = ?")
        .bind(record.user_id)
        .fetch_optional(&state.db)
        .await
        .ok()??;
    use sqlx::Row;
    let active: i64 = row.get("active");
    if active == 0 {
        return None;
    }
    let id: i64 = row.get("id");
    let role: String = row.get("role");
    Some((id, role == "admin"))
}

// Keep `studio` module referenced cleanly.
#[allow(dead_code)]
fn _touch() {
    let _ = studio::clean_slug;
}
