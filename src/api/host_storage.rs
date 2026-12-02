//! Admin host-storage API: read-only inventory (Tahap 0), Host Files browsing
//! (Tahap 1) and writes on admin-approved data roots (Tahap 2).
//!
//! Every handler extracts [`AdminUser`]; a non-admin calling any of these
//! routes directly gets 403 from the extractor, and the responses never
//! leak host paths to non-admin accounts (there is no non-admin route here
//! at all). Mutations are audited with `hostfile.*` / `hostroot.*` actions.
//!
//! Mount/format/pool operations (Tahap 3-4) are NOT implemented: there is no
//! endpoint here that mounts, formats or partitions a disk.

use std::path::PathBuf;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, AuthUser, ClientIp},
    error::{AppError, AppResult},
    host_storage::{self, HostRootDto, InventoryDto},
    state::AppState,
    storage::safe_path,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/storage/inventory", get(inventory))
        .route("/api/admin/storage/mounts", get(list_mounts))
        .route("/api/admin/files/roots", get(list_roots).post(create_root))
        .route("/api/admin/files/roots/{id}", delete(delete_root))
        .route("/api/admin/files/entries", get(list_entries))
        .route("/api/admin/files/download", get(download))
        .route("/api/admin/files/upload", post(upload))
        .route("/api/admin/files/actions", post(file_action))
}

// ---------------------------------------------------------------------------
// Tahap 0 — inventory
// ---------------------------------------------------------------------------

/// GET /api/admin/storage/inventory — live device/filesystem/mount snapshot.
async fn inventory(State(state): State<AppState>, _admin: AdminUser) -> Json<InventoryDto> {
    Json(host_storage::collect_inventory(&state.config))
}

/// GET /api/admin/storage/mounts — desired mount state (DB) next to the
/// observed mount table. Nothing here mounts or unmounts anything.
async fn list_mounts(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<serde_json::Value>> {
    let rows = sqlx::query(
        "SELECT id, filesystem_uuid, partition_uuid, device_wwn, last_device_path, \
         mount_point, filesystem_type, mount_options, desired_state, last_error \
         FROM managed_mounts ORDER BY mount_point",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot list managed mounts: {e}")))?;
    let desired: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            use sqlx::Row;
            json!({
                "id": row.get::<String, _>("id"),
                "filesystemUuid": row.get::<Option<String>, _>("filesystem_uuid"),
                "partitionUuid": row.get::<Option<String>, _>("partition_uuid"),
                "deviceWwn": row.get::<Option<String>, _>("device_wwn"),
                "lastDevicePath": row.get::<Option<String>, _>("last_device_path"),
                "mountPoint": row.get::<String, _>("mount_point"),
                "filesystemType": row.get::<String, _>("filesystem_type"),
                "mountOptions": row.get::<String, _>("mount_options"),
                "desiredState": row.get::<String, _>("desired_state"),
                "lastError": row.get::<Option<String>, _>("last_error"),
            })
        })
        .collect();
    let observed = host_storage::collect_inventory(&state.config).mounts;
    Ok(Json(json!({ "desired": desired, "observed": observed })))
}

// ---------------------------------------------------------------------------
// Host roots
// ---------------------------------------------------------------------------

/// GET /api/admin/files/roots — built-in roots plus registered roots.
async fn list_roots(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Vec<HostRootDto>>> {
    let roots = host_storage::list_roots(&state.db, &state.config).await?;
    Ok(Json(roots))
}

#[derive(Debug, Deserialize)]
struct CreateRootBody {
    label: String,
    path: String,
    mode: String,
}

/// POST /api/admin/files/roots — approve a host directory as a Host Files
/// root. `path` must exist and be a directory; pseudo-filesystems are
/// rejected, and `read-write` is refused for system directories and for
/// RAST's own data/storage directories.
async fn create_root(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<CreateRootBody>,
) -> AppResult<Json<serde_json::Value>> {
    let label = body.label.trim().to_string();
    if label.is_empty() || label.len() > 64 {
        return Err(AppError::bad_request("label is required (max 64 chars)"));
    }
    safe_path::validate_component(&label)?;
    if body.mode != "read-only" && body.mode != "read-write" {
        return Err(AppError::bad_request(
            "mode must be read-only or read-write",
        ));
    }
    if !body.path.starts_with('/') {
        return Err(AppError::bad_request("path must be absolute"));
    }
    let canonical =
        std::fs::canonicalize(&body.path).map_err(|_| AppError::NotFound("path not found"))?;
    if !canonical.is_dir() {
        return Err(AppError::bad_request("path is not a directory"));
    }
    if host_storage::forbidden_host_path(&canonical) {
        return Err(AppError::bad_request(
            "pseudo-filesystems cannot be host roots",
        ));
    }
    if body.mode == "read-write" {
        let data_dir = std::fs::canonicalize(&state.config.data_dir)
            .unwrap_or_else(|_| state.config.data_dir.clone());
        let storage_dir = std::fs::canonicalize(&state.config.storage_dir)
            .unwrap_or_else(|_| state.config.storage_dir.clone());
        if !host_storage::host_path_write_allowed(&canonical, &data_dir, &storage_dir) {
            return Err(AppError::bad_request(
                "read-write is not allowed here: system directories and RAST data stay read-only",
            ));
        }
    }
    let id =
        host_storage::insert_registered_root(&state.db, &label, &canonical, &body.mode, admin.0.id)
            .await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hostroot.create")
            .actor(&admin.0)
            .object("host_root", &id)
            .path(canonical.display().to_string())
            .success()
            .detail(format!("{} ({})", label, body.mode))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({
        "ok": true,
        "id": id,
        "label": label,
        "path": canonical.display().to_string(),
        "mode": body.mode,
    })))
}

/// DELETE /api/admin/files/roots/{id} — unregister a root (never its data).
async fn delete_root(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    if id == "host" || id == "rast" {
        return Err(AppError::bad_request(
            "built-in roots cannot be unregistered",
        ));
    }
    if !host_storage::delete_registered_root(&state.db, &id).await? {
        return Err(AppError::NotFound("host root not found"));
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hostroot.delete")
            .actor(&admin.0)
            .object("host_root", &id)
            .success()
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true, "id": id })))
}

// ---------------------------------------------------------------------------
// Tahap 1 — browsing / download
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct EntriesQuery {
    #[serde(rename = "rootId")]
    root_id: String,
    path: Option<String>,
    page: Option<i64>,
    #[serde(rename = "perPage")]
    per_page: Option<i64>,
}

/// GET /api/admin/files/entries?rootId=…&path=… — paginated host listing.
async fn list_entries(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<EntriesQuery>,
) -> AppResult<Json<serde_json::Value>> {
    let root = host_storage::resolve_root(&state.db, &state.config, &query.root_id).await?;
    let rel = query.path.as_deref().unwrap_or("/");
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query
        .per_page
        .unwrap_or(crate::storage::DEFAULT_PAGE_SIZE)
        .clamp(1, crate::storage::MAX_PAGE_SIZE);
    let (entries, total, truncated) =
        host_storage::list_host_entries(&root.base, rel, page, per_page)?;
    Ok(Json(json!({
        "rootId": root.id,
        "rootLabel": root.label,
        "path": rel,
        "mode": root.mode,
        "entries": entries,
        "total": total,
        "page": page,
        "perPage": per_page,
        "truncated": truncated,
    })))
}

#[derive(Debug, Deserialize)]
struct DownloadQuery {
    #[serde(rename = "rootId")]
    root_id: String,
    path: Option<String>,
}

/// GET /api/admin/files/download?rootId=…&path=… — stream one regular file.
/// Symlinks and non-regular files are refused.
async fn download(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<DownloadQuery>,
) -> AppResult<Response> {
    let root = host_storage::resolve_root(&state.db, &state.config, &query.root_id).await?;
    let rel = query.path.as_deref().unwrap_or("/");
    let path = host_storage::resolve_host_path(&root.base, rel)?;
    let md = tokio::fs::metadata(&path)
        .await
        .map_err(|_| AppError::NotFound("path not found"))?;
    if !md.is_file() {
        return Err(AppError::bad_request(
            "only regular files can be downloaded",
        ));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".into());
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| AppError::internal(format!("cannot open file: {e}")))?;
    let stream = ReaderStream::new(file);
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", name.replace('"', "'")),
            ),
            (header::CONTENT_LENGTH, md.len().to_string()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Tahap 2 — writes on approved read-write roots
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct UploadQuery {
    #[serde(rename = "rootId")]
    root_id: String,
    path: Option<String>,
    name: Option<String>,
    overwrite: Option<bool>,
}

/// POST /api/admin/files/upload?rootId=…&path=…&name=… — streamed upload into
/// a read-write root, written to a temp file in the same directory and then
/// renamed, so a failed upload never leaves a partial file behind.
async fn upload(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Query(query): Query<UploadQuery>,
    body: Bytes,
) -> AppResult<Json<serde_json::Value>> {
    let root = host_storage::resolve_root(&state.db, &state.config, &query.root_id).await?;
    if root.readonly() {
        return Err(AppError::Forbidden("host root is read-only"));
    }
    let dir = host_storage::resolve_host_path(&root.base, query.path.as_deref().unwrap_or("/"))?;
    if !dir.is_dir() {
        return Err(AppError::bad_request("path is not a directory"));
    }
    let name = query
        .name
        .as_deref()
        .ok_or_else(|| AppError::bad_request("name is required"))?;
    safe_path::validate_new_name(name)?;
    if body.len() as u64 > state.storage.max_upload_bytes {
        return Err(AppError::PayloadTooLarge("file is too large"));
    }
    let dest = dir.join(name);
    if dest.exists() && !query.overwrite.unwrap_or(false) {
        return Err(AppError::conflict("a file with this name already exists"));
    }
    let tmp_name = format!(".rast-host-tmp-{}", uuid::Uuid::new_v4().simple());
    let tmp_path = dir.join(&tmp_name);
    let write_result = async {
        let mut file = tokio::fs::File::create(&tmp_path)
            .await
            .map_err(|e| AppError::internal(format!("cannot create file: {e}")))?;
        file.write_all(&body)
            .await
            .map_err(|e| AppError::internal(format!("cannot write file: {e}")))?;
        file.sync_all()
            .await
            .map_err(|e| AppError::internal(format!("cannot sync file: {e}")))?;
        drop(file);
        tokio::fs::rename(&tmp_path, &dest)
            .await
            .map_err(|e| AppError::internal(format!("cannot store file: {e}")))?;
        Ok::<(), AppError>(())
    }
    .await;
    if let Err(e) = write_result {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(e);
    }
    let logical = match query.path.as_deref().unwrap_or("/") {
        "/" => format!("/{name}"),
        parent => format!("{parent}/{name}"),
    };
    audit_file(&state, &admin.0, &ip, "hostfile.upload", &logical).await;
    Ok(Json(
        json!({ "ok": true, "path": logical, "sizeBytes": body.len() }),
    ))
}

#[derive(Debug, Deserialize)]
struct ActionBody {
    action: String,
    #[serde(rename = "rootId")]
    root_id: String,
    path: Option<String>,
    name: Option<String>,
    #[serde(rename = "targetRootId")]
    target_root_id: Option<String>,
    #[serde(rename = "targetPath")]
    target_path: Option<String>,
    confirm: Option<bool>,
}

/// POST /api/admin/files/actions — `mkdir`, `rename`, `copy`, `move`,
/// `delete` on a read-write root. `delete` needs `confirm: true` and is
/// permanent (there is no cross-volume trash for host files yet).
async fn file_action(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<ActionBody>,
) -> AppResult<Json<serde_json::Value>> {
    let root = host_storage::resolve_root(&state.db, &state.config, &body.root_id).await?;
    if root.readonly() {
        return Err(AppError::Forbidden("host root is read-only"));
    }
    let rel = body.path.as_deref().unwrap_or("/");
    match body.action.as_str() {
        "mkdir" => {
            let name = body
                .name
                .as_deref()
                .ok_or_else(|| AppError::bad_request("name is required"))?;
            safe_path::validate_new_name(name)?;
            let dir = host_storage::resolve_host_path(&root.base, rel)?;
            if !dir.is_dir() {
                return Err(AppError::bad_request("path is not a directory"));
            }
            tokio::fs::create_dir(dir.join(name))
                .await
                .map_err(|e| AppError::internal(format!("cannot create directory: {e}")))?;
            let logical = join_logical(rel, name);
            audit_file(&state, &admin.0, &ip, "hostfile.mkdir", &logical).await;
            Ok(Json(json!({ "ok": true, "path": logical })))
        }
        "rename" => {
            let name = body
                .name
                .as_deref()
                .ok_or_else(|| AppError::bad_request("name is required"))?;
            safe_path::validate_new_name(name)?;
            let path = host_storage::resolve_host_path(&root.base, rel)?;
            let parent = path
                .parent()
                .ok_or_else(|| AppError::bad_request("cannot rename the root"))?;
            let dest = parent.join(name);
            if dest.exists() {
                return Err(AppError::conflict("a file with this name already exists"));
            }
            tokio::fs::rename(&path, &dest)
                .await
                .map_err(|e| AppError::internal(format!("cannot rename: {e}")))?;
            audit_file(&state, &admin.0, &ip, "hostfile.rename", rel).await;
            Ok(Json(
                json!({ "ok": true, "path": parent_logical(rel, name) }),
            ))
        }
        "copy" | "move" => {
            let src = host_storage::resolve_host_path(&root.base, rel)?;
            let dest_root_id = body.target_root_id.as_deref().unwrap_or(&body.root_id);
            let dest_root =
                host_storage::resolve_root(&state.db, &state.config, dest_root_id).await?;
            if dest_root.readonly() {
                return Err(AppError::Forbidden("destination host root is read-only"));
            }
            let dest_dir_rel = body.target_path.as_deref().unwrap_or("/");
            let dest_dir = host_storage::resolve_host_path(&dest_root.base, dest_dir_rel)?;
            if !dest_dir.is_dir() {
                return Err(AppError::bad_request("destination is not a directory"));
            }
            let file_name = src
                .file_name()
                .ok_or_else(|| AppError::bad_request("cannot copy the root"))?;
            let dest = dest_dir.join(file_name);
            if dest.exists() {
                return Err(AppError::conflict(
                    "a file with this name already exists at the destination",
                ));
            }
            let is_move = body.action == "move";
            copy_or_move(&src, &dest, is_move).await?;
            audit_file(
                &state,
                &admin.0,
                &ip,
                if is_move {
                    "hostfile.move"
                } else {
                    "hostfile.copy"
                },
                rel,
            )
            .await;
            Ok(Json(json!({ "ok": true, "path": rel })))
        }
        "delete" => {
            if !body.confirm.unwrap_or(false) {
                return Err(AppError::bad_request("delete requires confirm: true"));
            }
            if rel == "/" {
                return Err(AppError::bad_request("cannot delete the root"));
            }
            let path = host_storage::resolve_host_path(&root.base, rel)?;
            if path.is_dir() {
                tokio::fs::remove_dir_all(&path)
                    .await
                    .map_err(|e| AppError::internal(format!("cannot delete: {e}")))?;
            } else {
                tokio::fs::remove_file(&path)
                    .await
                    .map_err(|e| AppError::internal(format!("cannot delete: {e}")))?;
            }
            audit_file(&state, &admin.0, &ip, "hostfile.delete", rel).await;
            Ok(Json(json!({ "ok": true, "path": rel })))
        }
        other => Err(AppError::bad_request(format!("unknown action: {other}"))),
    }
}

fn join_logical(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_logical(path: &str, new_name: &str) -> String {
    match path.rfind('/') {
        Some(0) => format!("/{new_name}"),
        Some(idx) => format!("{}/{new_name}", &path[..idx]),
        None => format!("/{new_name}"),
    }
}

/// Copy a file (streamed) or a directory tree (bounded, blocking task);
/// for `move`, rename first and fall back to copy+delete across devices.
async fn copy_or_move(src: &PathBuf, dest: &PathBuf, is_move: bool) -> AppResult<()> {
    if is_move && tokio::fs::rename(src, dest).await.is_ok() {
        return Ok(());
    }
    let meta = tokio::fs::metadata(src)
        .await
        .map_err(|_| AppError::NotFound("path not found"))?;
    if meta.is_dir() {
        let src_for_copy = src.clone();
        let dest_for_copy = dest.clone();
        tokio::task::spawn_blocking(move || {
            copy_dir_recursive(&src_for_copy, &dest_for_copy, &mut 0)
        })
        .await
        .map_err(|e| AppError::internal(format!("copy task failed: {e}")))?
        .map_err(|e| AppError::internal(format!("cannot copy directory: {e}")))?;
        if is_move {
            tokio::fs::remove_dir_all(src)
                .await
                .map_err(|e| AppError::internal(format!("cannot remove source: {e}")))?;
        }
        Ok(())
    } else {
        tokio::fs::copy(src, dest)
            .await
            .map_err(|e| AppError::internal(format!("cannot copy file: {e}")))?;
        if is_move {
            tokio::fs::remove_file(src)
                .await
                .map_err(|e| AppError::internal(format!("cannot remove source: {e}")))?;
        }
        Ok(())
    }
}

/// Recursive directory copy, capped at 1.000 entries so one request cannot
/// walk an unbounded tree.
fn copy_dir_recursive(src: &PathBuf, dest: &PathBuf, count: &mut usize) -> std::io::Result<()> {
    std::fs::create_dir(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        *count += 1;
        if *count > 1_000 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "directory tree is too large to copy",
            ));
        }
        let dest_path = dest.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &dest_path, count)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), dest_path)?;
        }
        // Symlinks and special files are skipped, never followed.
    }
    Ok(())
}

async fn audit_file(state: &AppState, user: &AuthUser, ip: &ClientIp, action: &str, path: &str) {
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(action)
            .actor(user)
            .object("host_file", path)
            .path(path)
            .success()
            .ip(ip.as_string()),
    )
    .await;
}
