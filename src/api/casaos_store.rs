//! Admin-only CasaOS App Store API (separate second app market alongside
//! RAST's native Package Center).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path as FsPath},
};

use axum::{
    extract::{Path, Query, State},
    routing::{get, patch, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

use crate::{
    api::apps::{self, AppWorkerOverride, EnvInput},
    audit::{self, AuditLog},
    auth::{AdminUser, ClientIp},
    casaos_store::{self, template, AppQuery},
    db,
    docker::{compose, containers::derive_status, protocol},
    error::{AppError, AppResult},
    state::AppState,
};

mod adoption;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/admin/casa-store/sources",
            get(list_sources).post(add_source),
        )
        .route(
            "/api/admin/casa-store/sources/{id}",
            patch(update_source).delete(delete_source),
        )
        .route("/api/admin/casa-store/sync", post(sync_all))
        .route("/api/admin/casa-store/sources/{id}/sync", post(sync_one))
        .route("/api/admin/casa-store/categories", get(list_categories))
        .route("/api/admin/casa-store/apps", get(list_apps))
        .route("/api/admin/casa-store/apps/{id}", get(get_app))
        .route(
            "/api/admin/casa-store/apps/{id}/schema",
            get(get_app_install_schema),
        )
        .route(
            "/api/admin/casa-store/apps/{id}/install",
            post(install_store_app),
        )
        .route(
            "/api/admin/casa-store/preview-compose",
            post(preview_custom_compose),
        )
        .route(
            "/api/admin/casa-store/custom-install",
            post(custom_install_app),
        )
        .route(
            "/api/admin/casa-store/adopt/{app}/plan",
            get(adoption::adoption_plan),
        )
        .route(
            "/api/admin/casa-store/adopt/{app}",
            post(adoption::adopt_casa_app),
        )
        .route("/api/admin/casa-store/instances", get(list_instances))
        .route(
            "/api/admin/casa-store/instances/{id}/detach",
            post(detach_instance),
        )
        .route(
            "/api/admin/casa-store/instances/{id}/config",
            get(get_instance_config),
        )
        .route(
            "/api/admin/casa-store/instances/{id}",
            axum::routing::delete(delete_instance),
        )
        .route(
            "/api/admin/casa-store/instances/{id}/start",
            post(start_instance),
        )
        .route(
            "/api/admin/casa-store/instances/{id}/stop",
            post(stop_instance),
        )
        .route(
            "/api/admin/casa-store/instances/{id}/restart",
            post(restart_instance),
        )
        .route(
            "/api/admin/casa-store/instances/{id}/update",
            post(update_instance),
        )
}

async fn list_sources(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Vec<casaos_store::CasaStoreSource>>> {
    Ok(Json(casaos_store::list_sources(&state.db).await?))
}

#[derive(Debug, Deserialize)]
struct AddSourceBody {
    name: String,
    url: String,
}

async fn add_source(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<AddSourceBody>,
) -> AppResult<Json<casaos_store::CasaStoreSource>> {
    let created = casaos_store::add_source(&state.db, &body.name, &body.url).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.source.add")
            .actor(&admin.0)
            .object("casa_store_source", created.id.clone())
            .success()
            .detail(format!("Added CasaOS store source {}", created.url))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(created))
}

#[derive(Debug, Deserialize)]
struct UpdateSourceBody {
    enabled: bool,
}

async fn update_source(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<UpdateSourceBody>,
) -> AppResult<Json<casaos_store::CasaStoreSource>> {
    let updated = casaos_store::set_source_enabled(&state.db, &id, body.enabled).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.source.toggle")
            .actor(&admin.0)
            .object("casa_store_source", id)
            .success()
            .detail(format!("enabled={}", body.enabled))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(updated))
}

async fn delete_source(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    casaos_store::delete_source(&state.db, &id).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.source.delete")
            .actor(&admin.0)
            .object("casa_store_source", id)
            .success()
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn sync_all(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Vec<casaos_store::SyncSourceResult>>> {
    let results = casaos_store::sync_sources(&state.db, None).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.sync")
            .actor(&admin.0)
            .object("casa_store", "all")
            .success()
            .detail(format!("Synced {} store sources", results.len()))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(results))
}

async fn sync_one(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Vec<casaos_store::SyncSourceResult>>> {
    let results = casaos_store::sync_sources(&state.db, Some(&id)).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.sync")
            .actor(&admin.0)
            .object("casa_store_source", id)
            .success()
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(results))
}

async fn list_categories(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Vec<casaos_store::CasaStoreCategory>>> {
    Ok(Json(casaos_store::list_categories(&state.db).await?))
}

async fn list_apps(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(q): Query<AppQuery>,
) -> AppResult<Json<casaos_store::AppListPage>> {
    Ok(Json(casaos_store::query_apps(&state.db, &q).await?))
}

async fn get_app(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<String>,
) -> AppResult<Json<casaos_store::CasaStoreAppDetail>> {
    casaos_store::get_app_detail(&state.db, &id)
        .await?
        .map(Json)
        .ok_or(AppError::NotFound("store app not found"))
}

async fn get_app_install_schema(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let detail = casaos_store::get_app_detail(&state.db, &id)
        .await?
        .ok_or(AppError::NotFound("store app not found"))?;
    let schema = template::extract_install_schema(&detail.compose_yaml, &detail.app_id)?;
    let ports: Vec<u16> = schema
        .ports
        .iter()
        .filter_map(|p| p.host_port.parse::<u16>().ok())
        .collect();
    let conflicts = template::detect_port_conflicts(&state.config, &state.docker, &ports).await;
    Ok(Json(json!({
        "schema": schema,
        "portConflicts": conflicts,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewComposeBody {
    app_id: Option<String>,
    compose: String,
}

async fn preview_custom_compose(
    State(state): State<AppState>,
    _admin: AdminUser,
    Json(body): Json<PreviewComposeBody>,
) -> AppResult<Json<Value>> {
    let app_id = body.app_id.as_deref().unwrap_or("custom-app");
    let schema = template::extract_install_schema(&body.compose, app_id)?;
    let ports: Vec<u16> = schema
        .ports
        .iter()
        .filter_map(|p| p.host_port.parse::<u16>().ok())
        .collect();
    let conflicts = template::detect_port_conflicts(&state.config, &state.docker, &ports).await;
    Ok(Json(json!({
        "schema": schema,
        "portConflicts": conflicts,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallStoreAppBody {
    title: Option<String>,
    #[serde(default)]
    overrides: template::InstallOverrides,
    compose_override: Option<String>,
    webui_scheme: Option<String>,
    webui_port: Option<u16>,
    webui_index: Option<String>,
    start: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomInstallBody {
    app_id: Option<String>,
    title: Option<String>,
    icon_url: Option<String>,
    category: Option<String>,
    tagline: Option<String>,
    compose: String,
    #[serde(default)]
    overrides: template::InstallOverrides,
    webui_scheme: Option<String>,
    webui_port: Option<u16>,
    webui_index: Option<String>,
    start: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInstanceBody {
    title: Option<String>,
    compose_override: Option<String>,
    overrides: Option<template::InstallOverrides>,
    webui_scheme: Option<String>,
    webui_port: Option<u16>,
    webui_index: Option<String>,
    redeploy: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteInstanceQuery {
    remove_volumes: Option<bool>,
    #[serde(rename = "removeAppData")]
    remove_app_data: Option<bool>,
}

struct InstanceMeta {
    id: String,
    managed_app_id: String,
    app_id: String,
    title: String,
    project_name: String,
    appdata_dir: String,
    webui_scheme: String,
    webui_port: Option<i64>,
    webui_index: String,
    compose_template: String,
    overrides_json: String,
    policy_json: String,
}

async fn install_store_app(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<InstallStoreAppBody>,
) -> AppResult<Json<Value>> {
    let detail = casaos_store::get_app_detail(&state.db, &id)
        .await?
        .ok_or(AppError::NotFound("store app not found"))?;
    let compose_template = body
        .compose_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&detail.compose_yaml)
        .to_string();

    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&detail.title)
        .to_string();

    let default_port = body
        .webui_port
        .or_else(|| detail.port_map.trim().parse::<u16>().ok());
    let scheme = body
        .webui_scheme
        .as_deref()
        .unwrap_or(&detail.scheme)
        .to_string();
    let index_path = body
        .webui_index
        .as_deref()
        .unwrap_or(&detail.index_path)
        .to_string();

    install_casa_instance(
        &state,
        &admin,
        &ip,
        InstallSpec {
            store_app_id: Some(detail.id),
            raw_app_id: detail.app_id,
            title,
            icon_url: detail.icon_url,
            category: detail.category,
            tagline: detail.tagline,
            source_name: detail.source_name,
            compose_template,
            overrides: body.overrides,
            webui_scheme: scheme,
            webui_port: default_port,
            webui_index: index_path,
            start: body.start.unwrap_or(true),
            adoption: None,
        },
    )
    .await
}

async fn custom_install_app(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<CustomInstallBody>,
) -> AppResult<Json<Value>> {
    let compose_template = body.compose.trim().to_string();
    if compose_template.is_empty() {
        return Err(AppError::bad_request("compose YAML must not be empty"));
    }
    let raw_app_id = body
        .app_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            body.title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("custom-app")
        .to_string();
    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&raw_app_id)
        .to_string();

    install_casa_instance(
        &state,
        &admin,
        &ip,
        InstallSpec {
            store_app_id: None,
            raw_app_id,
            title,
            icon_url: body.icon_url.unwrap_or_default(),
            category: body
                .category
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Custom".to_string()),
            tagline: body.tagline.unwrap_or_default(),
            source_name: "custom".to_string(),
            compose_template,
            overrides: body.overrides,
            webui_scheme: body.webui_scheme.unwrap_or_else(|| "http".to_string()),
            webui_port: body.webui_port,
            webui_index: body.webui_index.unwrap_or_else(|| "/".to_string()),
            start: body.start.unwrap_or(true),
            adoption: None,
        },
    )
    .await
}

struct InstallSpec {
    store_app_id: Option<String>,
    raw_app_id: String,
    title: String,
    icon_url: String,
    category: String,
    tagline: String,
    source_name: String,
    compose_template: String,
    overrides: template::InstallOverrides,
    webui_scheme: String,
    webui_port: Option<u16>,
    webui_index: String,
    start: bool,
    adoption: Option<template::RenderedInstallPlan>,
}

async fn install_casa_instance(
    state: &AppState,
    admin: &AdminUser,
    ip: &ClientIp,
    spec: InstallSpec,
) -> AppResult<Json<Value>> {
    let adopted = spec.adoption.is_some();
    let plan = match &spec.adoption {
        Some(plan) => plan.clone(),
        None => template::render_install_plan(
            &spec.compose_template,
            &spec.raw_app_id,
            &spec.overrides,
        )?,
    };
    protocol::validate_project_name(&plan.project_name).map_err(AppError::bad_request)?;
    if adopted {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM casa_app_instances WHERE project_name = ? OR appdata_dir = ?)")
            .bind(&plan.project_name).bind(&plan.appdata_dir).fetch_one(&state.db).await?;
        if exists {
            return Err(AppError::Conflict(
                "CasaOS app is already managed by RAST Store".into(),
            ));
        }
        if spec.start {
            return Err(AppError::bad_request("adoption must not start containers"));
        }
    } else {
        ensure_project_available(state, &plan.project_name, None).await?;
    }

    let webui_scheme = normalize_scheme(&spec.webui_scheme)?;
    let webui_index = normalize_index_path(&spec.webui_index)?;
    let webui_port = spec
        .webui_port
        .or_else(|| {
            plan.webui_port
                .as_deref()
                .and_then(|s| s.trim().parse::<u16>().ok())
        })
        .or_else(|| plan.host_ports.first().copied())
        .map(i64::from);

    let env_inputs: Vec<EnvInput> = plan
        .env_entries
        .iter()
        .map(|(key, value, secret)| EnvInput {
            key: key.clone(),
            value: value.clone(),
            secret: *secret,
        })
        .collect();

    let worker_override = AppWorkerOverride {
        project: Some(plan.project_name.clone()),
        policy: Some(plan.policy.clone()),
    };
    // Concurrent attempts must never share a staging directory or clean up each other's files.
    let instance_id = uuid::Uuid::new_v4();
    let adoption_slug = format!("adopt-{}", instance_id.simple());
    let slug_hint = if adopted {
        &adoption_slug
    } else {
        &plan.project_name
    };
    let staged = apps::stage_and_validate_casa_app(
        state,
        admin,
        &spec.title,
        Some(slug_hint),
        &plan.compose_yaml,
        &env_inputs,
        &worker_override,
    )
    .await?;

    let instance_id = instance_id.to_string();
    let app_id = template::normalize_app_id(&spec.raw_app_id);
    let overrides_json = serde_json::to_string(&spec.overrides)
        .map_err(|e| AppError::internal(format!("cannot encode overrides: {e}")))?;
    let policy_json = serde_json::to_string(&plan.policy)
        .map_err(|e| AppError::internal(format!("cannot encode policy: {e}")))?;
    let initial_status = if spec.start { "deploying" } else { "stopped" };

    let mut tx = state.db.begin().await?;
    let insert_app = sqlx::query(
        "INSERT INTO apps (id, name, slug, compose, env_json, status, last_error, created_by, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, '', ?, ?, ?)",
    )
    .bind(&staged.id)
    .bind(&staged.name)
    .bind(&staged.slug)
    .bind(&staged.compose_text)
    .bind(&staged.env_json)
    .bind(initial_status)
    .bind(staged.created_by)
    .bind(staged.now)
    .bind(staged.now)
    .execute(&mut *tx)
    .await;
    if let Err(err) = insert_app {
        drop(tx);
        apps::cleanup_staged_casa_app_dir(state, &staged.slug);
        return Err(err.into());
    }

    let insert_inst = sqlx::query(
        "INSERT INTO casa_app_instances (
            id, managed_app_id, store_app_id, app_id, title, icon_url, category, tagline,
            source_name, project_name, appdata_dir, webui_scheme, webui_port, webui_index,
            compose_template, overrides_json, policy_json, adopted_from_casaos, created_at, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&instance_id)
    .bind(&staged.id)
    .bind(&spec.store_app_id)
    .bind(&app_id)
    .bind(&staged.name)
    .bind(&spec.icon_url)
    .bind(&spec.category)
    .bind(&spec.tagline)
    .bind(&spec.source_name)
    .bind(&plan.project_name)
    .bind(&plan.appdata_dir)
    .bind(&webui_scheme)
    .bind(webui_port)
    .bind(&webui_index)
    .bind(&spec.compose_template)
    .bind(&overrides_json)
    .bind(&policy_json)
    .bind(adopted)
    .bind(staged.now)
    .bind(staged.now)
    .execute(&mut *tx)
    .await;
    if let Err(err) = insert_inst {
        drop(tx);
        apps::cleanup_staged_casa_app_dir(state, &staged.slug);
        return Err(err.into());
    }
    if let Err(err) = tx.commit().await {
        apps::cleanup_staged_casa_app_dir(state, &staged.slug);
        return Err(err.into());
    }

    let job_id = if spec.start {
        Some(apps::enqueue_casa_app_action(state, &staged.id, "deploy", &admin.0).await?)
    } else {
        None
    };

    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(if adopted {
            "casastore.app.adopt"
        } else {
            "casastore.app.install"
        })
        .actor(&admin.0)
        .object("casa_app_instance", &instance_id)
        .path(&plan.project_name)
        .success()
        .detail(format!(
            "installed {} (app_id={}, source={})",
            staged.name, app_id, spec.source_name
        ))
        .ip(ip.as_string()),
    )
    .await;

    Ok(Json(json!({
        "instanceId": instance_id,
        "managedAppId": staged.id,
        "slug": staged.slug,
        "projectName": plan.project_name,
        "appdataDir": plan.appdata_dir,
        "webuiScheme": webui_scheme,
        "webuiPort": webui_port,
        "webuiIndex": webui_index,
        "status": initial_status,
        "jobId": job_id,
    })))
}

async fn list_instances(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT
            c.id, c.managed_app_id, c.store_app_id, c.app_id, c.title, c.icon_url,
            c.category, c.tagline, c.source_name, c.project_name, c.appdata_dir,
            c.webui_scheme, c.webui_port, c.webui_index,
            c.adopted_from_casaos, c.created_at, c.updated_at,
            a.slug, a.env_json, a.status, a.last_error
         FROM casa_app_instances c
         JOIN apps a ON a.id = c.managed_app_id
         ORDER BY c.created_at DESC",
    )
    .fetch_all(&state.db)
    .await?;

    let (containers_by_project, docker_ok, docker_reason) = probe_all_by_project(&state).await;

    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let project_name: String = row.get("project_name");
        let stored_status: String = row.get("status");
        let containers = containers_by_project
            .get(&project_name)
            .cloned()
            .unwrap_or_default();
        let status = derive_status(&containers, &stored_status);
        let env_json: String = row.get("env_json");
        let (env_count, secret_count) = count_env_entries(&env_json);

        items.push(json!({
            "id": row.get::<String, _>("id"),
            "managedAppId": row.get::<String, _>("managed_app_id"),
            "storeAppId": row.get::<Option<String>, _>("store_app_id"),
            "appId": row.get::<String, _>("app_id"),
            "title": row.get::<String, _>("title"),
            "iconUrl": row.get::<String, _>("icon_url"),
            "category": row.get::<String, _>("category"),
            "tagline": row.get::<String, _>("tagline"),
            "sourceName": row.get::<String, _>("source_name"),
            "projectName": project_name,
            "slug": row.get::<String, _>("slug"),
            "appdataDir": row.get::<String, _>("appdata_dir"),
            "webuiScheme": row.get::<String, _>("webui_scheme"),
            "webuiPort": row.get::<Option<i64>, _>("webui_port"),
            "webuiIndex": row.get::<String, _>("webui_index"),
            "status": status,
            "lastError": row.get::<String, _>("last_error"),
            "containers": containers,
            "ports": collect_container_ports(&containers),
            "envCount": env_count,
            "secretCount": secret_count,
            "adoptedFromCasaos": row.get::<i64, _>("adopted_from_casaos") != 0,
            "createdAt": row.get::<i64, _>("created_at"),
            "updatedAt": row.get::<i64, _>("updated_at"),
        }));
    }

    Ok(Json(json!({
        "items": items,
        "docker": {
            "available": docker_ok,
            "reason": docker_reason,
        }
    })))
}

async fn get_instance_config(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let row = sqlx::query(
        "SELECT
            c.id, c.managed_app_id, c.app_id, c.title, c.project_name, c.appdata_dir,
            c.webui_scheme, c.webui_port, c.webui_index, c.compose_template, c.overrides_json,
            a.compose, a.env_json
         FROM casa_app_instances c
         JOIN apps a ON a.id = c.managed_app_id
         WHERE c.id = ? OR c.managed_app_id = ?",
    )
    .bind(&id)
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound("CasaOS app instance not found"))?;

    let env_json: String = row.get("env_json");
    let env = sanitize_env_preview(&env_json);
    let overrides_json: String = row.get("overrides_json");
    let overrides: Value = serde_json::from_str(&overrides_json).unwrap_or_else(|_| json!({}));

    Ok(Json(json!({
        "id": row.get::<String, _>("id"),
        "managedAppId": row.get::<String, _>("managed_app_id"),
        "appId": row.get::<String, _>("app_id"),
        "title": row.get::<String, _>("title"),
        "projectName": row.get::<String, _>("project_name"),
            "appdataDir": row.get::<String, _>("appdata_dir"),
            "webuiScheme": row.get::<String, _>("webui_scheme"),
            "webuiPort": row.get::<Option<i64>, _>("webui_port"),
            "webuiIndex": row.get::<String, _>("webui_index"),
            "compose": row.get::<String, _>("compose"),
            "composeTemplate": row.get::<String, _>("compose_template"),
            "env": env,
            "overrides": overrides,
    })))
}

async fn start_instance(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    instance_lifecycle_action(&state, &admin, &ip, &id, "start", "starting").await
}

async fn stop_instance(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    instance_lifecycle_action(&state, &admin, &ip, &id, "stop", "stopping").await
}

async fn restart_instance(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    instance_lifecycle_action(&state, &admin, &ip, &id, "restart", "restarting").await
}

async fn instance_lifecycle_action(
    state: &AppState,
    admin: &AdminUser,
    ip: &ClientIp,
    instance_id: &str,
    action: &str,
    pending_status: &str,
) -> AppResult<Json<Value>> {
    let inst = load_instance_meta(&state.db, instance_id).await?;
    let job_id =
        apps::enqueue_casa_app_action(state, &inst.managed_app_id, action, &admin.0).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(format!("casastore.instance.{action}"))
            .actor(&admin.0)
            .object("casa_app_instance", &inst.id)
            .path(&inst.project_name)
            .success()
            .detail(format!("job {job_id}"))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({
        "instanceId": inst.id,
        "managedAppId": inst.managed_app_id,
        "jobId": job_id,
        "status": pending_status,
    })))
}

async fn update_instance(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<UpdateInstanceBody>,
) -> AppResult<Json<Value>> {
    let inst = load_instance_meta(&state.db, &id).await?;
    let adopted: bool =
        sqlx::query_scalar("SELECT adopted_from_casaos FROM casa_app_instances WHERE id = ?")
            .bind(&inst.id)
            .fetch_one(&state.db)
            .await?;
    if adopted {
        // The fresh-install renderer rewrites names, mount flags and env keys.
        // Never feed an adopted template through that path.
        return Err(AppError::bad_request("adopted apps require a preservation-aware update flow; template updates are not enabled yet"));
    }
    let compose_template = body
        .compose_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&inst.compose_template)
        .to_string();
    if compose_template.is_empty() {
        return Err(AppError::bad_request("compose template is empty"));
    }

    let mut overrides = match body.overrides {
        Some(ov) => ov,
        None => serde_json::from_str::<template::InstallOverrides>(&inst.overrides_json)
            .unwrap_or_default(),
    };
    // Keep the existing project name authoritative across updates.
    overrides.project_name = Some(inst.project_name.clone());
    if overrides
        .appdata_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
        && !inst.appdata_dir.is_empty()
    {
        overrides.appdata_dir = Some(inst.appdata_dir.clone());
    }

    let plan = template::render_install_plan(&compose_template, &inst.app_id, &overrides)?;
    let env_inputs: Vec<EnvInput> = plan
        .env_entries
        .iter()
        .map(|(key, value, secret)| EnvInput {
            key: key.clone(),
            value: value.clone(),
            secret: *secret,
        })
        .collect();
    let worker_override = AppWorkerOverride {
        project: Some(inst.project_name.clone()),
        policy: Some(plan.policy.clone()),
    };

    apps::update_staged_casa_app(
        &state,
        &inst.managed_app_id,
        &plan.compose_yaml,
        &env_inputs,
        &worker_override,
    )
    .await?;

    let new_title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&inst.title)
        .to_string();
    let new_scheme = normalize_scheme(body.webui_scheme.as_deref().unwrap_or(&inst.webui_scheme))?;
    let new_index = normalize_index_path(body.webui_index.as_deref().unwrap_or(&inst.webui_index))?;
    let new_port = body
        .webui_port
        .map(i64::from)
        .or(inst.webui_port)
        .or_else(|| plan.host_ports.first().copied().map(i64::from));

    let overrides_json = serde_json::to_string(&overrides)
        .map_err(|e| AppError::internal(format!("cannot encode overrides: {e}")))?;
    let policy_json = serde_json::to_string(&plan.policy)
        .map_err(|e| AppError::internal(format!("cannot encode policy: {e}")))?;
    let now = db::now_ms();

    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE apps SET name = ?, updated_at = ? WHERE id = ?")
        .bind(&new_title)
        .bind(now)
        .bind(&inst.managed_app_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "UPDATE casa_app_instances
         SET title = ?, appdata_dir = ?, webui_scheme = ?, webui_port = ?, webui_index = ?,
             compose_template = ?, overrides_json = ?, policy_json = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&new_title)
    .bind(&plan.appdata_dir)
    .bind(&new_scheme)
    .bind(new_port)
    .bind(&new_index)
    .bind(&compose_template)
    .bind(&overrides_json)
    .bind(&policy_json)
    .bind(now)
    .bind(&inst.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let job_id = if body.redeploy.unwrap_or(true) {
        Some(
            apps::enqueue_casa_app_action(&state, &inst.managed_app_id, "redeploy", &admin.0)
                .await?,
        )
    } else {
        None
    };

    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.instance.update")
            .actor(&admin.0)
            .object("casa_app_instance", &inst.id)
            .path(&inst.project_name)
            .success()
            .ip(ip.as_string()),
    )
    .await;

    Ok(Json(json!({
        "instanceId": inst.id,
        "managedAppId": inst.managed_app_id,
        "jobId": job_id,
        "status": if job_id.is_some() { "deploying" } else { "updated" },
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetachBody {
    confirm: bool,
}

async fn detach_instance(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<DetachBody>,
) -> AppResult<Json<Value>> {
    if !body.confirm {
        return Err(AppError::bad_request(
            "explicit detach confirmation required",
        ));
    }
    // The FK cascades to the instance registration. No Docker worker is called.
    let row = sqlx::query(
        "DELETE FROM apps WHERE id = (
            SELECT managed_app_id FROM casa_app_instances WHERE id = ? AND adopted_from_casaos = 1
         ) RETURNING id, slug",
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound("adopted CasaOS app instance not found"))?;
    let app_id: String = row.get("id");
    let slug: String = row.get("slug");
    let mut warnings = Vec::new();
    if let Err(error) = apps::cleanup_detached_casa_app(&state, &slug) {
        tracing::warn!(%slug, %error, "could not clean up detached CasaOS staging files");
        warnings.push("RAST registration removed, but staging files could not be fully cleaned up");
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.app.detach")
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("app", &app_id)
            .path(&slug)
            .success(),
    )
    .await;
    Ok(Json(
        json!({"instanceId": id, "managedAppId": app_id, "warnings": warnings}),
    ))
}

async fn delete_instance(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Query(query): Query<DeleteInstanceQuery>,
) -> AppResult<Json<Value>> {
    let inst = load_instance_meta(&state.db, &id).await?;
    let remove_volumes = query.remove_volumes.unwrap_or(false);
    let remove_appdata = query.remove_app_data.unwrap_or(false);

    let policy = serde_json::from_str::<compose::ComposePolicy>(&inst.policy_json).ok();
    let worker_override = AppWorkerOverride {
        project: Some(inst.project_name.clone()),
        policy,
    };

    let Json(mut result) = apps::delete_managed_app_with_override(
        &state,
        &admin,
        &inst.managed_app_id,
        remove_volumes,
        &worker_override,
    )
    .await?;

    let mut appdata_removed = false;
    if remove_appdata && !inst.appdata_dir.is_empty() {
        match safe_remove_casa_appdata(&inst.appdata_dir) {
            Ok(removed) => appdata_removed = removed,
            Err(msg) => {
                if let Some(arr) = result.get_mut("warnings").and_then(Value::as_array_mut) {
                    arr.push(json!(msg));
                }
            }
        }
    }

    if let Some(obj) = result.as_object_mut() {
        obj.insert("instanceId".into(), json!(inst.id));
        obj.insert("appdataRemoved".into(), json!(appdata_removed));
    }

    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casastore.instance.delete")
            .actor(&admin.0)
            .object("casa_app_instance", &inst.id)
            .path(&inst.project_name)
            .success()
            .detail(format!(
                "removeVolumes={remove_volumes}, removeAppData={remove_appdata}"
            ))
            .ip(ip.as_string()),
    )
    .await;

    Ok(Json(result))
}

async fn load_instance_meta(db: &sqlx::SqlitePool, id: &str) -> AppResult<InstanceMeta> {
    let row = sqlx::query(
        "SELECT id, managed_app_id, app_id, title, project_name, appdata_dir,
                webui_scheme, webui_port, webui_index, compose_template,
                overrides_json, policy_json
         FROM casa_app_instances
         WHERE id = ? OR managed_app_id = ?",
    )
    .bind(id)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound("CasaOS app instance not found"))?;

    Ok(InstanceMeta {
        id: row.get("id"),
        managed_app_id: row.get("managed_app_id"),
        app_id: row.get("app_id"),
        title: row.get("title"),
        project_name: row.get("project_name"),
        appdata_dir: row.get("appdata_dir"),
        webui_scheme: row.get("webui_scheme"),
        webui_port: row.get("webui_port"),
        webui_index: row.get("webui_index"),
        compose_template: row.get("compose_template"),
        overrides_json: row.get("overrides_json"),
        policy_json: row.get("policy_json"),
    })
}

async fn ensure_project_available(
    state: &AppState,
    project_name: &str,
    ignore_instance_id: Option<&str>,
) -> AppResult<()> {
    let existing: Option<String> =
        sqlx::query_scalar("SELECT id FROM casa_app_instances WHERE project_name = ?")
            .bind(project_name)
            .fetch_optional(&state.db)
            .await?;
    if let Some(id) = existing {
        if ignore_instance_id != Some(id.as_str()) {
            return Err(AppError::Conflict(format!(
                "Compose project '{project_name}' is already managed by CasaOS App Store"
            )));
        }
    }

    if state.docker.enabled {
        if let Ok(data) = state.docker.all_containers().await {
            if let Some(items) = data.get("items").and_then(Value::as_array) {
                let conflict = items.iter().any(|c| {
                    c.get("project")
                        .and_then(Value::as_str)
                        .is_some_and(|p| p == project_name)
                });
                if conflict {
                    return Err(AppError::Conflict(format!(
                        "Docker Compose project '{project_name}' already has containers on this host; choose a different Project Name or adopt it from CasaOS Migration"
                    )));
                }
            }
        }
    }
    Ok(())
}

async fn probe_all_by_project(
    state: &AppState,
) -> (BTreeMap<String, Vec<Value>>, bool, Option<String>) {
    if !state.docker.enabled {
        return (
            BTreeMap::new(),
            false,
            Some("Docker integration is disabled (RAST_DOCKER_ENABLED=false)".to_string()),
        );
    }
    match state.docker.all_containers().await {
        Ok(data) => {
            let mut grouped: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            if let Some(items) = data.get("items").and_then(Value::as_array) {
                for container in items {
                    let project = container
                        .get("project")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if !project.is_empty() {
                        grouped.entry(project).or_default().push(container.clone());
                    }
                }
            }
            (grouped, true, None)
        }
        Err(error) => (BTreeMap::new(), false, Some(error.to_string())),
    }
}

fn collect_container_ports(containers: &[Value]) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for container in containers {
        let Some(ports) = container.get("ports").and_then(Value::as_array) else {
            continue;
        };
        for port in ports {
            let cport = port
                .get("containerPort")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let hport = port.get("hostPort").and_then(Value::as_u64);
            let proto = port
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("tcp");
            let key = format!("{cport}/{proto}/{hport:?}");
            if seen.insert(key) {
                out.push(port.clone());
            }
        }
    }
    out
}

fn count_env_entries(env_json: &str) -> (usize, usize) {
    let Ok(items) = serde_json::from_str::<Vec<Value>>(env_json) else {
        return (0, 0);
    };
    let total = items.len();
    let secrets = items
        .iter()
        .filter(|item| item.get("secret").and_then(Value::as_bool).unwrap_or(false))
        .count();
    (total, secrets)
}

fn sanitize_env_preview(env_json: &str) -> Vec<Value> {
    let Ok(items) = serde_json::from_str::<Vec<Value>>(env_json) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let key = item.get("key")?.as_str()?.to_string();
            let secret = item.get("secret").and_then(Value::as_bool).unwrap_or(false);
            let value = if secret {
                apps::MASKED_ENV_VALUE.to_string()
            } else {
                item.get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            Some(json!({
                "key": key,
                "secret": secret,
                "value": value,
            }))
        })
        .collect()
}

fn normalize_scheme(raw: &str) -> AppResult<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "http" {
        Ok("http".to_string())
    } else if s == "https" {
        Ok("https".to_string())
    } else {
        Err(AppError::bad_request(
            "webuiScheme must be 'http' or 'https'",
        ))
    }
}

fn normalize_index_path(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(AppError::bad_request(
            "webuiIndex contains invalid characters",
        ));
    }
    if trimmed.is_empty() {
        Ok("/".to_string())
    } else if trimmed.starts_with('/') {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("/{trimmed}"))
    }
}

fn safe_remove_casa_appdata(appdata_dir: &str) -> Result<bool, String> {
    safe_remove_appdata_under(appdata_dir, FsPath::new("/DATA/AppData"))
}

fn safe_remove_appdata_under(appdata_dir: &str, root: &FsPath) -> Result<bool, String> {
    let path = FsPath::new(appdata_dir);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "refused to remove unsafe appdata path {appdata_dir}"
        ));
    }
    if !path.starts_with(root) || path == root {
        return Err(format!(
            "AppData removal is restricted to subdirectories under {} (kept {appdata_dir})",
            root.display()
        ));
    }
    // Check that neither the root nor any component along the relative path is a symlink.
    let root_meta = std::fs::symlink_metadata(root)
        .map_err(|e| format!("cannot inspect AppData root {}: {e}", root.display()))?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(format!(
            "AppData root {} is not a real directory",
            root.display()
        ));
    }
    let rel = path
        .strip_prefix(root)
        .map_err(|_| format!("invalid appdata path {appdata_dir}"))?;
    let mut cursor = root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(format!("refused invalid component in {appdata_dir}"));
        };
        cursor.push(seg);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refused to traverse or remove symlink component {}",
                        cursor.display()
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(format!("cannot inspect {}: {err}", cursor.display())),
        }
    }
    let canon_root =
        std::fs::canonicalize(root).map_err(|e| format!("cannot verify AppData root: {e}"))?;
    let canon_target = std::fs::canonicalize(&cursor)
        .map_err(|e| format!("cannot verify appdata path {appdata_dir}: {e}"))?;
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Err(format!(
            "refused to remove path outside {} ({appdata_dir})",
            root.display()
        ));
    }
    std::fs::remove_dir_all(&canon_target)
        .map_err(|e| format!("could not remove {appdata_dir}: {e}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appdata_removal_rejects_symlink_parents_and_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("AppData");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = root.join("linked");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert!(safe_remove_appdata_under(root.to_str().unwrap(), &root).is_err());
        assert!(safe_remove_appdata_under(link.to_str().unwrap(), &root).is_err());
        assert!(safe_remove_appdata_under(link.join("child").to_str().unwrap(), &root).is_err());

        let safe_dir = root.join("realapp");
        std::fs::create_dir_all(safe_dir.join("sub")).unwrap();
        assert!(safe_remove_appdata_under(safe_dir.to_str().unwrap(), &root).unwrap());
        assert!(!safe_dir.exists());
    }
}
