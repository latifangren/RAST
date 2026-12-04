//! Admin host-storage API: read-only inventory (Tahap 0), Host Files browsing
//! (Tahap 1), writes on admin-approved data roots (Tahap 2), mount/unmount
//! of existing filesystems as jobs (Tahap 3), format / partition-create
//! / partition-delete as confirmed jobs (Tahap 4), and the CasaOS
//! coexistence report + Compose import preview (Tahap 5, read-only).
//! Host trash (proposal §7) is part of the file API: trashing is a
//! same-volume rename into `.rast-trash`, restore puts the item back,
//! and permanent delete only happens inside the trash view. Share bindings
//! to host subfolders (proposal §7) are managed here too: one binding per
//! share, resolved by the user file API instead of the share container.
//!
//! Every handler extracts [`AdminUser`]; a non-admin calling any of these
//! routes directly gets 403 from the extractor, and the responses never
//! leak host paths to non-admin accounts (there is no non-admin route here
//! at all). Mutations are audited with `hostfile.*` / `hostroot.*` /
//! `hoststorage.*` actions. Mounts run through the privileged helper and
//! the `storage_operations` journal; the HTTP server itself never mounts
//! anything. Tahap 5 never deletes CasaOS or moves `/DATA`: it reports
//! and maps, and ownership moves only by an explicit later step.

use std::path::PathBuf;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, AuthUser, ClientIp},
    error::{AppError, AppResult},
    host_storage::{
        self, casaos,
        client::{HelperError, StorageHelperClient},
        jobs,
        protocol::{DeviceIdentity, SmbShareSpec, SmbStatusInfo},
        smb, HostRootDto, InventoryDto, ShareLocationDto, TrashDto,
    },
    state::AppState,
    storage::safe_path,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/storage/inventory", get(inventory))
        .route(
            "/api/admin/storage/mounts",
            get(list_mounts).post(create_mount),
        )
        .route(
            "/api/admin/storage/mounts/{id}/unmount",
            post(unmount_mount),
        )
        .route(
            "/api/admin/storage/operations",
            get(list_operations).post(create_destructive_operation),
        )
        .route("/api/admin/storage/operations/{id}", get(get_operation))
        .route(
            "/api/admin/storage/operations/{id}/confirm",
            post(confirm_operation),
        )
        .route(
            "/api/admin/storage/operations/{id}/cancel",
            post(cancel_operation),
        )
        .route("/api/admin/files/roots", get(list_roots).post(create_root))
        .route("/api/admin/files/roots/{id}", delete(delete_root))
        .route("/api/admin/files/entries", get(list_entries))
        .route("/api/admin/files/download", get(download))
        .route("/api/admin/files/upload", post(upload))
        .route("/api/admin/files/actions", post(file_action))
        .route("/api/admin/files/trash", get(list_trash))
        .route("/api/admin/files/trash/empty", post(empty_trash))
        .route("/api/admin/files/trash/{id}/restore", post(restore_trash))
        .route("/api/admin/files/trash/{id}/delete", post(delete_trash))
        .route(
            "/api/admin/files/share-locations",
            get(list_share_locations).post(bind_share_location),
        )
        .route(
            "/api/admin/files/share-locations/{shareId}",
            delete(unbind_share_location),
        )
        .route("/api/admin/storage/casaos", get(casaos_report))
        .route(
            "/api/admin/storage/casaos/mounts/adopt",
            post(adopt_casaos_mount),
        )
        .route(
            "/api/admin/storage/casaos/mounts/detach",
            post(detach_casaos_mount),
        )
        .route(
            "/api/admin/storage/casaos/apps/{app}/import",
            post(import_casaos_app),
        )
        .route(
            "/api/admin/storage/casaos/imports",
            get(list_casaos_imports),
        )
        .route(
            "/api/admin/storage/casaos/imports/{id}",
            delete(delete_casaos_import),
        )
        .route(
            "/api/admin/storage/casaos/imports/{id}/handover-autostart",
            post(handover_autostart),
        )
        .route(
            "/api/admin/storage/casaos/imports/{id}/revert-autostart",
            post(revert_autostart),
        )
        .route(
            "/api/admin/storage/casaos/removal-readiness",
            get(casaos_removal_readiness),
        )
        .route("/api/admin/storage/casaos/remove", post(remove_casaos))
        .route(
            "/api/admin/storage/casaos/apps/{app}",
            get(casaos_app_preview),
        )
        .route(
            "/api/admin/storage/casaos/smb-preview",
            get(casaos_smb_preview),
        )
        .route(
            "/api/admin/storage/casaos/smb-import",
            post(import_casaos_smb_share),
        )
        .route(
            "/api/admin/storage/casaos/apps/{app}/adopt",
            post(adopt_casaos_app_metadata),
        )
        .route("/api/admin/storage/disks/{name}/smart", get(disk_smart))
        .route("/api/admin/smb/status", get(smb_status))
        .route(
            "/api/admin/smb/shares",
            get(list_smb_shares).post(create_smb_share),
        )
        .route(
            "/api/admin/smb/shares/{id}",
            axum::routing::patch(update_smb_share).delete(delete_smb_share),
        )
        .route("/api/admin/smb/apply", post(apply_smb_config))
        .route(
            "/api/admin/smb/accounts",
            get(list_smb_accounts).post(upsert_smb_account),
        )
        .route(
            "/api/admin/smb/accounts/{username}/disable",
            post(disable_smb_account),
        )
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
    // The helper is optional: mounts still list when it is down, but the UI
    // disables the mount/unmount buttons. The probe is capped so a hung
    // helper cannot stall this read.
    let helper_available = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        StorageHelperClient::default().available(),
    )
    .await
    .unwrap_or(false);
    Ok(Json(json!({
        "desired": desired,
        "observed": observed,
        "helper": { "available": helper_available },
    })))
}

// ---------------------------------------------------------------------------
// Tahap 3 — mount/unmount jobs
// ---------------------------------------------------------------------------

/// POST /api/admin/storage/mounts — create a mount job for an existing
/// filesystem (202 + the operation). The request only names a UUID and a
/// policy mountpoint; the runner re-derives everything from the live
/// inventory and the helper re-verifies it again before mounting.
async fn create_mount(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<jobs::MountRequestBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let uuid = host_storage::policy::validate_filesystem_uuid(&body.filesystem_uuid)
        .map_err(AppError::bad_request)?;
    let mount_point = host_storage::policy::validate_mount_point(&body.mount_point)
        .map_err(AppError::bad_request)?;
    let options = host_storage::policy::validate_mount_options(&body.options)
        .map_err(AppError::bad_request)?;
    let body = jobs::MountRequestBody {
        filesystem_uuid: uuid,
        mount_point: mount_point.to_string_lossy().into_owned(),
        read_only: body.read_only,
        options,
        filesystem: None,
    };
    let (op, created) = jobs::create_operation(
        &state.db,
        admin.0.id,
        "mount",
        &body.filesystem_uuid,
        &body.summary(),
    )
    .await?;
    if created {
        tokio::spawn(jobs::run_mount_job(state.clone(), op.id.clone()));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "operation": jobs::operation_json(&op),
            "deduped": !created,
            "preview": {
                "filesystemUuid": body.filesystem_uuid,
                "mountPoint": body.mount_point,
                "readOnly": body.read_only,
                "options": host_storage::policy::describe_flags(body.read_only, &body.options),
            },
        })),
    ))
}

/// GET /api/admin/storage/operations — recent operations, newest first.
async fn list_operations(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<OperationsQuery>,
) -> AppResult<Json<Vec<serde_json::Value>>> {
    let rows = jobs::list_operations(&state.db, query.limit.unwrap_or(20)).await?;
    Ok(Json(rows.iter().map(jobs::operation_json).collect()))
}

#[derive(Debug, Deserialize)]
struct OperationsQuery {
    limit: Option<i64>,
}

/// GET /api/admin/storage/operations/{id} — one operation's state.
async fn get_operation(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let op = jobs::get_operation(&state.db, &id)
        .await?
        .ok_or(AppError::NotFound("storage operation not found"))?;
    Ok(Json(jobs::operation_json(&op)))
}

/// POST /api/admin/storage/mounts/{id}/unmount — create an unmount job for a
/// managed mount (202 + the operation). `{id}` is the `managed_mounts` id.
async fn unmount_mount(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let row = sqlx::query(
        "SELECT filesystem_uuid, mount_point, filesystem_type, mount_options, desired_state \
         FROM managed_mounts WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot load managed mount: {e}")))?
    .ok_or(AppError::NotFound("managed mount not found"))?;
    use sqlx::Row;
    let desired_state: String = row.get("desired_state");
    if desired_state != "mounted" {
        return Err(AppError::conflict(format!(
            "managed mount is not mounted (desired state: {desired_state})"
        )));
    }
    let filesystem_uuid: Option<String> = row.get("filesystem_uuid");
    let mount_point: String = row.get("mount_point");
    let Some(filesystem_uuid) = filesystem_uuid else {
        return Err(AppError::conflict(
            "managed mount has no filesystem UUID; unmount it by hand",
        ));
    };
    let stored: serde_json::Value =
        serde_json::from_str(&row.get::<String, _>("mount_options")).unwrap_or(json!({}));
    let body = jobs::MountRequestBody {
        filesystem_uuid: filesystem_uuid.clone(),
        mount_point: mount_point.clone(),
        read_only: stored
            .get("readOnly")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
        options: stored
            .get("options")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        filesystem: Some(row.get("filesystem_type")),
    };
    let (op, created) = jobs::create_operation(
        &state.db,
        admin.0.id,
        "unmount",
        &filesystem_uuid,
        &body.summary(),
    )
    .await?;
    if created {
        tokio::spawn(jobs::run_unmount_job(state.clone(), op.id.clone()));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "operation": jobs::operation_json(&op),
            "deduped": !created,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Tahap 4 — destructive operations: format / partition-create /
// partition-delete. Each one is created in `awaiting_confirmation` with a
// preview, a one-shot confirmation token and a step-up requirement; the
// runner only starts after POST .../confirm with the token plus a TOTP
// code (when the admin has 2FA) or the admin password (otherwise).
// Pool creation stays out of scope (proposal §14.3: no pool until
// recovery is defined).
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CreateDestructiveBody {
    operation: String,
    #[serde(default)]
    target: Option<jobs::PartitionTargetBody>,
    #[serde(default)]
    filesystem: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(rename = "devicePath", default)]
    device_path: Option<String>,
    #[serde(rename = "deviceSizeBytes", default)]
    device_size_bytes: Option<u64>,
    #[serde(rename = "deviceSerial", default)]
    device_serial: Option<String>,
    #[serde(rename = "sizeBytes", default)]
    size_bytes: Option<u64>,
}

/// Which step-up a confirm needs: a TOTP code when the admin has 2FA,
/// otherwise the admin password.
async fn step_up_method(state: &AppState, admin_id: i64) -> AppResult<&'static str> {
    if crate::auth::totp::is_enabled(&state.db, admin_id).await? {
        Ok("totp")
    } else {
        Ok("password")
    }
}

async fn audit_destructive_created(state: &AppState, admin: &AdminUser, op: &jobs::OperationRow) {
    let mut log = AuditLog::new(format!("hoststorage.{}.create", op.operation))
        .object("storage_operation", op.id.clone())
        .path(op.target_identity.clone())
        .detail("created, awaiting confirmation");
    log.user_id = Some(admin.0.id);
    log.username = admin.0.username.clone();
    audit::record_with_events(&state.db, &state.events, log.success()).await;
}

/// POST /api/admin/storage/operations — create a destructive operation in
/// `awaiting_confirmation` (201 + the operation, a preview, the one-shot
/// confirmation token, the word the UI asks the admin to type, the step-up
/// method and the expiry). Nothing is written to any disk here; the
/// runner only starts after a confirm. A live duplicate returns the
/// existing operation without a token (it was shown once, at creation).
async fn create_destructive_operation(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<CreateDestructiveBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let inventory = host_storage::collect_inventory(&state.config);
    let step_up = step_up_method(&state, admin.0.id).await?;
    let (op, created, token, confirm_word, preview) = match body.operation.as_str() {
        "format" => {
            let target = body
                .target
                .ok_or_else(|| AppError::bad_request("target is required"))?;
            let filesystem = body
                .filesystem
                .ok_or_else(|| AppError::bad_request("filesystem is required"))?;
            if !host_storage::policy::SUPPORTED_FILESYSTEMS.contains(&filesystem.as_str()) {
                return Err(AppError::bad_request(format!(
                    "filesystem not supported for formatting: {filesystem}"
                )));
            }
            let label = host_storage::policy::validate_format_label(
                &filesystem,
                body.label.as_deref().unwrap_or(""),
            )
            .map_err(AppError::bad_request)?;
            let (device, partition) = jobs::find_partition_by_number(
                &inventory,
                &target.device_path,
                target.partition_number,
            )
            .ok_or_else(|| AppError::bad_request("no such partition in the live inventory"))?;
            if partition.mount_point.is_some() {
                return Err(AppError::bad_request(
                    "partition is mounted; unmount it before formatting",
                ));
            }
            if jobs::device_is_system_disk(&inventory, &state.config, &device.path) {
                return Err(AppError::bad_request(
                    "disk holds the running system; it can never be formatted",
                ));
            }
            if jobs::partition_is_managed_or_root(&state.db, partition).await {
                return Err(AppError::bad_request(
                    "partition is a managed mount or a Host Files root",
                ));
            }
            let request = jobs::FormatRequestBody {
                target: target.clone(),
                filesystem: filesystem.clone(),
                label,
            };
            let (op, created, token) = jobs::create_awaiting_operation(
                &state.db,
                admin.0.id,
                "format",
                &request.target.target_identity(),
                &request.summary(),
            )
            .await?;
            let preview = json!({
                "devicePath": device.path,
                "deviceModel": device.model,
                "partitionPath": partition.path,
                "partitionNumber": target.partition_number,
                "sizeBytes": partition.size_bytes,
                "currentFilesystem": partition.filesystem,
                "currentFilesystemUuid": partition.uuid,
                "filesystem": filesystem,
                "label": request.label,
                "warning": format!("All data on {} will be destroyed.", partition.path),
            });
            (op, created, token, partition.path.clone(), preview)
        }
        "partition-create" => {
            let device_path = body
                .device_path
                .ok_or_else(|| AppError::bad_request("devicePath is required"))?;
            let device_size = body
                .device_size_bytes
                .ok_or_else(|| AppError::bad_request("deviceSizeBytes is required"))?;
            let size = body
                .size_bytes
                .ok_or_else(|| AppError::bad_request("sizeBytes is required"))?;
            let device = inventory
                .devices
                .iter()
                .find(|device| device.path == device_path)
                .ok_or_else(|| AppError::bad_request("no such device in the live inventory"))?;
            if device.size_bytes != device_size
                || body
                    .device_serial
                    .as_ref()
                    .is_some_and(|serial| device.serial.as_deref() != Some(serial.as_str()))
            {
                return Err(AppError::bad_request(
                    "disk identity changed since the preview",
                ));
            }
            if device.readonly {
                return Err(AppError::bad_request("disk is read-only"));
            }
            if jobs::device_is_system_disk(&inventory, &state.config, &device.path) {
                return Err(AppError::bad_request(
                    "disk holds the running system; it can never be partitioned",
                ));
            }
            let used: u64 = device.partitions.iter().map(|p| p.size_bytes).sum();
            let estimated_free = device.size_bytes.saturating_sub(used);
            host_storage::policy::validate_partition_size(size, estimated_free)
                .map_err(AppError::bad_request)?;
            let request = jobs::PartitionCreateRequestBody {
                device_path: device_path.clone(),
                device_size_bytes: device_size,
                device_serial: body.device_serial.clone(),
                size_bytes: size,
            };
            let (op, created, token) = jobs::create_awaiting_operation(
                &state.db,
                admin.0.id,
                "partition-create",
                &format!("{device_path} +{size} bytes"),
                &request.summary(),
            )
            .await?;
            let preview = json!({
                "devicePath": device.path,
                "deviceModel": device.model,
                "deviceSizeBytes": device.size_bytes,
                "estimatedFreeBytes": estimated_free,
                "sizeBytes": size,
                "warning": "A new partition is created in the largest free gap; existing data is not touched, but the partition table is rewritten.",
            });
            (op, created, token, device_path.clone(), preview)
        }
        "partition-delete" => {
            let target = body
                .target
                .ok_or_else(|| AppError::bad_request("target is required"))?;
            let (device, partition) = jobs::find_partition_by_number(
                &inventory,
                &target.device_path,
                target.partition_number,
            )
            .ok_or_else(|| AppError::bad_request("no such partition in the live inventory"))?;
            if partition.mount_point.is_some() {
                return Err(AppError::bad_request(
                    "partition is mounted; unmount it before deleting",
                ));
            }
            if jobs::device_is_system_disk(&inventory, &state.config, &device.path) {
                return Err(AppError::bad_request(
                    "disk holds the running system; its partitions can never be deleted",
                ));
            }
            if jobs::partition_is_managed_or_root(&state.db, partition).await {
                return Err(AppError::bad_request(
                    "partition is a managed mount or a Host Files root",
                ));
            }
            let request = jobs::PartitionDeleteRequestBody {
                target: target.clone(),
            };
            let (op, created, token) = jobs::create_awaiting_operation(
                &state.db,
                admin.0.id,
                "partition-delete",
                &request.target.target_identity(),
                &request.summary(),
            )
            .await?;
            let preview = json!({
                "devicePath": device.path,
                "deviceModel": device.model,
                "partitionPath": partition.path,
                "partitionNumber": target.partition_number,
                "sizeBytes": partition.size_bytes,
                "currentFilesystem": partition.filesystem,
                "currentFilesystemUuid": partition.uuid,
                "warning": format!("All data on {} will be destroyed.", partition.path),
            });
            (op, created, token, partition.path.clone(), preview)
        }
        other => {
            return Err(AppError::bad_request(format!(
                "operation must be format, partition-create or partition-delete, not {other}"
            )));
        }
    };
    if created {
        audit_destructive_created(&state, &admin, &op).await;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "operation": jobs::operation_json(&op),
            "deduped": !created,
            "confirmation": if created { Some(token) } else { None },
            "confirmWord": confirm_word,
            "stepUp": step_up,
            "expiresAt": op.created_at + jobs::CONFIRMATION_TTL_SECS * 1000,
            "preview": preview,
        })),
    ))
}

#[derive(Debug, Deserialize)]
struct ConfirmBody {
    confirmation: String,
    #[serde(default)]
    totp: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

/// POST /api/admin/storage/operations/{id}/confirm — confirm a destructive
/// operation with its one-shot token plus the step-up (TOTP code when the
/// admin has 2FA, else the admin password). Every call counts as an
/// attempt: at 5 the operation is failed (`confirmation_locked`), so a
/// stolen session cannot brute-force the token or the step-up. On success
/// the runner starts and the operation is returned.
async fn confirm_operation(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<String>,
    Json(body): Json<ConfirmBody>,
) -> AppResult<Json<serde_json::Value>> {
    let op = jobs::get_operation(&state.db, &id)
        .await?
        .ok_or(AppError::NotFound("storage operation not found"))?;
    if op.state != "awaiting_confirmation" {
        return Err(AppError::bad_request(format!(
            "operation is {}, not awaiting confirmation",
            op.state
        )));
    }
    if op.actor_user_id != admin.0.id {
        return Err(AppError::bad_request(
            "only the administrator who created the operation can confirm it",
        ));
    }
    let attempts = jobs::record_confirm_attempt(&state.db, &state.events, &id).await?;
    if attempts >= jobs::MAX_CONFIRM_ATTEMPTS {
        return Err(AppError::bad_request(
            "too many failed confirmation attempts; create the operation again",
        ));
    }
    if crate::auth::totp::is_enabled(&state.db, admin.0.id).await? {
        let code = body.totp.as_deref().unwrap_or("");
        let verified = crate::auth::totp::verify_user_second_factor(
            &state.db,
            &state.secrets,
            admin.0.id,
            code,
        )
        .await?;
        if verified.is_none() {
            return Err(AppError::bad_request("invalid second-factor code"));
        }
    } else {
        let password = body.password.as_deref().unwrap_or("");
        let hash: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?")
                .bind(admin.0.id)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| AppError::internal(format!("cannot load admin account: {e}")))?;
        let Some(hash) = hash else {
            return Err(AppError::internal("admin account not found"));
        };
        if !crate::auth::password::verify_password(password, &hash)? {
            return Err(AppError::bad_request("invalid password"));
        }
    }
    let op = jobs::confirm_awaiting_operation(
        &state.db,
        &state.events,
        &id,
        admin.0.id,
        &body.confirmation,
    )
    .await?;
    jobs::spawn_runner(state.clone(), &op);
    let mut log = AuditLog::new(format!("hoststorage.{}.confirm", op.operation))
        .object("storage_operation", op.id.clone())
        .path(op.target_identity.clone())
        .detail("confirmed with step-up; runner started");
    log.user_id = Some(admin.0.id);
    log.username = admin.0.username.clone();
    audit::record_with_events(&state.db, &state.events, log.success()).await;
    Ok(Json(json!({ "operation": jobs::operation_json(&op) })))
}

/// POST /api/admin/storage/operations/{id}/cancel — cancel a destructive
/// operation that is still awaiting confirmation. Nothing has run yet.
async fn cancel_operation(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let op = jobs::cancel_awaiting_operation(&state.db, &state.events, &id, admin.0.id).await?;
    Ok(Json(json!({ "operation": jobs::operation_json(&op) })))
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
    // One descriptor that follows no link, on the same inode that was
    // checked (upstream `e916d19`): a name swapped for a symlink between
    // the check and the open is refused instead of followed. The stream
    // is capped at the checked size, so the body never exceeds the
    // declared Content-Length even if the file grows mid-download.
    let (file, len) = host_storage::open_checked_file(&path).await?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".into());
    let stream = ReaderStream::new(file.take(len));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", name.replace('"', "'")),
            ),
            (header::CONTENT_LENGTH, len.to_string()),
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
/// `trash`, `delete`, `extract` on a read-write root. `trash` moves the entry
/// into the root's `.rast-trash` (same volume, recoverable); `delete` needs
/// `confirm: true` and is permanent; `extract` unpacks a zip/tar/tar.gz
/// archive into a new directory (refused when the destination exists).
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
        "trash" => {
            if !body.confirm.unwrap_or(false) {
                return Err(AppError::bad_request("trash requires confirm: true"));
            }
            if rel == "/" {
                return Err(AppError::bad_request("cannot trash the root"));
            }
            let item = host_storage::trash_entry(&state.db, &root, rel, &admin.0.username).await?;
            audit_file(&state, &admin.0, &ip, "hostfile.trash", rel).await;
            Ok(Json(json!({ "ok": true, "path": rel, "trashId": item.id })))
        }
        "extract" => {
            if rel == "/" {
                return Err(AppError::bad_request("cannot extract the root"));
            }
            let archive = host_storage::resolve_host_path(&root.base, rel)?;
            let meta = tokio::fs::metadata(&archive)
                .await
                .map_err(|_| AppError::NotFound("path not found"))?;
            if !meta.is_file() {
                return Err(AppError::bad_request(
                    "only a regular file can be extracted",
                ));
            }
            let file_name = archive
                .file_name()
                .ok_or_else(|| AppError::bad_request("cannot extract the root"))?
                .to_string_lossy()
                .into_owned();
            let format = host_storage::extract::detect_archive_format(&file_name)?;
            let dest_name = match body.name.as_deref() {
                Some(name) => {
                    safe_path::validate_new_name(name)?;
                    name.to_string()
                }
                None => {
                    let stem = host_storage::extract::default_extract_dir_name(&file_name)?;
                    safe_path::validate_new_name(&stem)?;
                    stem
                }
            };
            let parent = archive
                .parent()
                .ok_or_else(|| AppError::bad_request("cannot extract the root"))?;
            let dest = parent.join(&dest_name);
            if dest.exists() {
                return Err(AppError::conflict("destination directory already exists"));
            }
            tokio::fs::create_dir(&dest).await.map_err(|e| {
                AppError::internal(format!("cannot create destination directory: {e}"))
            })?;
            let dest_logical = parent_logical(rel, &dest_name);
            let archive_for_task = archive.clone();
            let dest_for_task = dest.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                host_storage::extract::extract_host_archive(
                    &archive_for_task,
                    &dest_for_task,
                    format,
                )
            })
            .await
            .map_err(|e| AppError::internal(format!("extract task failed: {e}")))?;
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(e) => {
                    // The extractor removes the destination on failure; this
                    // only covers a task that died before it could.
                    let _ = tokio::fs::remove_dir_all(&dest).await;
                    return Err(e);
                }
            };
            audit_file(&state, &admin.0, &ip, "hostfile.extract", rel).await;
            Ok(Json(json!({
                "ok": true,
                "path": dest_logical,
                "files": outcome.files,
                "dirs": outcome.dirs,
                "bytes": outcome.bytes,
            })))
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

#[derive(Debug, Deserialize)]
struct TrashQuery {
    #[serde(rename = "rootId")]
    root_id: String,
}

#[derive(Debug, Deserialize)]
struct EmptyTrashBody {
    #[serde(rename = "rootId")]
    root_id: String,
    confirm: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct TrashItemBody {
    confirm: Option<bool>,
}

/// GET /api/admin/files/trash?rootId=... — trashed items of one root.
async fn list_trash(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<TrashQuery>,
) -> AppResult<Json<Vec<TrashDto>>> {
    let root = host_storage::resolve_root(&state.db, &state.config, &query.root_id).await?;
    Ok(Json(host_storage::list_trash(&state.db, &root).await?))
}

/// Resolve the root a trash item belongs to (the handler only knows the
/// item id). A degraded root fails closed, so nothing can be restored onto
/// a missing disk.
async fn trash_root(state: &AppState, id: &str) -> AppResult<host_storage::ResolvedHostRoot> {
    let root_id = host_storage::trash_root_id(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("trash item not found"))?;
    host_storage::resolve_root(&state.db, &state.config, &root_id).await
}

/// POST /api/admin/files/trash/{id}/restore — move the item back to its
/// original path (409 when something already occupies that path).
async fn restore_trash(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let root = trash_root(&state, &id).await?;
    let original = host_storage::restore_trash_item(&state.db, &root, &id).await?;
    audit_file(&state, &admin.0, &ip, "hostfile.trash.restore", &original).await;
    Ok(Json(json!({ "ok": true, "path": original })))
}

/// POST /api/admin/files/trash/{id}/delete — permanently delete one trashed
/// item. Needs `confirm: true`; this cannot be undone.
async fn delete_trash(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<TrashItemBody>,
) -> AppResult<Json<serde_json::Value>> {
    if !body.confirm.unwrap_or(false) {
        return Err(AppError::bad_request(
            "permanent delete requires confirm: true",
        ));
    }
    let root = trash_root(&state, &id).await?;
    let original = host_storage::delete_trash_item(&state.db, &root, &id).await?;
    audit_file(&state, &admin.0, &ip, "hostfile.trash.delete", &original).await;
    Ok(Json(json!({ "ok": true, "path": original })))
}

/// POST /api/admin/files/trash/empty — permanently delete every trashed
/// item of a root. Needs `confirm: true`.
async fn empty_trash(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<EmptyTrashBody>,
) -> AppResult<Json<serde_json::Value>> {
    if !body.confirm.unwrap_or(false) {
        return Err(AppError::bad_request("empty trash requires confirm: true"));
    }
    let root = host_storage::resolve_root(&state.db, &state.config, &body.root_id).await?;
    if root.readonly() {
        return Err(AppError::Forbidden("host root is read-only"));
    }
    let purged = host_storage::empty_trash(&state.db, &root).await?;
    audit_file(&state, &admin.0, &ip, "hostfile.trash.empty", "/").await;
    Ok(Json(json!({ "ok": true, "purged": purged })))
}

// ---------------------------------------------------------------------------
// Share bindings to host subfolders (proposal §7)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct BindShareBody {
    #[serde(rename = "shareId")]
    share_id: String,
    #[serde(rename = "rootId")]
    root_id: String,
    #[serde(rename = "relativePath")]
    relative_path: String,
}

/// GET /api/admin/files/share-locations — all share → host subfolder
/// bindings. Host paths are only ever shown to administrators.
async fn list_share_locations(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Vec<ShareLocationDto>>> {
    Ok(Json(host_storage::list_share_locations(&state.db).await?))
}

/// POST /api/admin/files/share-locations — bind a share to a host
/// subfolder (one binding per share; re-binding replaces it). The share
/// then serves the host subfolder to its members instead of its container.
async fn bind_share_location(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<BindShareBody>,
) -> AppResult<Json<ShareLocationDto>> {
    let dto = host_storage::bind_share_location(
        &state.db,
        &body.share_id,
        &body.root_id,
        &body.relative_path,
        &admin.0.username,
    )
    .await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hostshare.bind")
            .actor(&admin.0)
            .object("share", dto.share_id.clone())
            .path(format!("{}:/{}", dto.root_label, dto.relative_path))
            .success()
            .detail(format!("share {} bound to host folder", dto.share_name))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(dto))
}

/// DELETE /api/admin/files/share-locations/{shareId} — unbind a share; it
/// serves its container again.
async fn unbind_share_location(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(share_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let bound = host_storage::unbind_share_location(&state.db, &share_id).await?;
    if !bound {
        return Err(AppError::NotFound("share has no host binding"));
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hostshare.unbind")
            .actor(&admin.0)
            .object("share", share_id)
            .success()
            .detail("share unbound from host folder; serves its container again".to_string())
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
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

// ---------------------------------------------------------------------------
// Tahap 5 — CasaOS coexistence report + Compose import preview (read-only)
// ---------------------------------------------------------------------------

/// GET /api/admin/storage/casaos — the coexistence report: CasaOS detection,
/// AppData inventory with per-app Compose mappings, mount ownership, and
/// port conflicts. Nothing here moves, deletes or starts anything.
async fn casaos_report(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<casaos::CasaOsReport>> {
    let managed = managed_mount_points(&state.db).await?;
    let mut report = casaos::build_report(&state.config, &state.docker, &managed).await;
    report.imports = casaos::list_imports(&state.db).await?;
    report.adopted_mounts = managed;
    Ok(Json(report))
}

/// Mountpoints recorded as RAST managed mounts (adopted or mounted).
async fn managed_mount_points(db: &sqlx::SqlitePool) -> AppResult<Vec<String>> {
    use sqlx::Row;
    Ok(sqlx::query("SELECT mount_point FROM managed_mounts")
        .fetch_all(db)
        .await
        .map_err(|e| AppError::internal(format!("cannot list managed mounts: {e}")))?
        .iter()
        .map(|row| row.get::<String, _>("mount_point"))
        .collect())
}

/// A CasaOS application name as it appears under `/DATA/AppData`: one safe
/// component, no traversal, no hidden entries.
fn valid_casa_app_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.starts_with('.') {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    if !(first.is_ascii_alphanumeric() || first == '_') {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Shared read-only mapping for preview/import/adopt, including root-private
/// native CasaOS sources read through the storage helper. Nothing is started.
async fn load_casa_mapping(state: &AppState, app: &str) -> AppResult<casaos::ComposeMapping> {
    load_casa_mapping_at(
        state,
        std::path::Path::new(casaos::APPDATA_DIR),
        &StorageHelperClient::default(),
        app,
    )
    .await
}

async fn load_casa_mapping_at(
    state: &AppState,
    root: &std::path::Path,
    helper: &StorageHelperClient,
    app: &str,
) -> AppResult<casaos::ComposeMapping> {
    if !valid_casa_app_name(app) {
        return Err(AppError::bad_request("invalid CasaOS application name"));
    }
    let scan = casaos::scan_appdata_at(root);
    let Some(found) = scan.apps.iter().find(|entry| entry.name == app) else {
        return Err(AppError::NotFound("CasaOS application not found"));
    };
    let Some(compose) = &found.compose else {
        return crate::host_storage::casaos_mapping::native_mapping(helper, app)
            .await?
            .ok_or(AppError::NotFound("CasaOS application has no Compose file"));
    };
    let compose_path = std::path::Path::new(&found.path).join(&compose.filename);
    let normalized = state
        .docker
        .compose_inspect(&compose_path.display().to_string())
        .await?;
    Ok(casaos::map_compose(
        &normalized,
        std::path::Path::new(&found.path),
    ))
}

/// GET /api/admin/storage/casaos/apps/{app} — the import preview for one
/// CasaOS application: its services, images, published ports, volumes and
/// environment variable names, plus what a RAST-managed import would have
/// to change. Read-only; nothing is imported or started.
async fn casaos_app_preview(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(app): Path<String>,
) -> AppResult<Json<casaos::ComposeMapping>> {
    Ok(Json(load_casa_mapping(&state, &app).await?))
}

/// GET /api/admin/storage/casaos/smb-preview — read-only parse of CasaOS's
/// Samba include. Never imports or writes either Samba configuration file.
async fn casaos_smb_preview(_admin: AdminUser) -> AppResult<Json<serde_json::Value>> {
    let include_mode = std::fs::read_to_string(smb::MAIN_SMB_CONF_PATH)
        .map(|text| smb::detect_include_mode(&text).to_string())
        .unwrap_or_else(|_| "unreadable".into());
    let conf_path = std::path::Path::new(smb::CASA_SMB_CONF_PATH);
    let (readable, shares, error) = match std::fs::read_to_string(conf_path) {
        Ok(text) => (true, smb::parse_casa_smb_conf(&text), None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, Vec::new(), None),
        Err(e) => (
            false,
            Vec::new(),
            Some(format!("cannot read CasaOS SMB config: {e}")),
        ),
    };
    Ok(Json(json!({
        "configPath": smb::CASA_SMB_CONF_PATH,
        "readable": readable,
        "error": error,
        "includeMode": include_mode,
        "shares": shares,
        "migrationIsOptIn": true,
        "writesConfig": false,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportCasaSmbShareBody {
    casa_share_name: String,
    host_root_id: String,
    #[serde(default)]
    target_share_name: Option<String>,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    read_only: Option<bool>,
    #[serde(default)]
    guest_ok: Option<bool>,
    #[serde(default)]
    browseable: Option<bool>,
    #[serde(default)]
    valid_users: Vec<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

/// POST /api/admin/storage/casaos/smb-import — opt-in conversion of one
/// selected CasaOS share from `/etc/samba/smb.casa.conf` into RAST's
/// `smb_shares` table. Never modifies `/etc/samba/smb.casa.conf`, and defaults
/// `enabled = false` + `guestOk = false` so the share is staged safely until
/// cutover.
async fn import_casaos_smb_share(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<ImportCasaSmbShareBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let casa_text = match tokio::fs::read_to_string(smb::CASA_SMB_CONF_PATH).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::NotFound(
                "CasaOS SMB configuration file not found",
            ));
        }
        Err(e) => {
            return Err(AppError::internal(format!(
                "cannot read CasaOS SMB config: {e}"
            )));
        }
    };
    import_casaos_smb_share_from_text(&state, &admin, &ip, &casa_text, body).await
}

async fn import_casaos_smb_share_from_text(
    state: &AppState,
    admin: &AdminUser,
    ip: &ClientIp,
    casa_text: &str,
    body: ImportCasaSmbShareBody,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let parsed = smb::parse_casa_smb_conf(casa_text);
    let casa_share = parsed
        .into_iter()
        .find(|s| s.share_name == body.casa_share_name)
        .ok_or(AppError::NotFound(
            "selected share was not found in CasaOS SMB configuration",
        ))?;

    let root = host_storage::resolve_registered_root(&state.db, &body.host_root_id).await?;
    let (relative_path, resolved) =
        smb::map_casa_share_into_root(&casa_share, &root.base).map_err(AppError::bad_request)?;
    let read_only = body
        .read_only
        .unwrap_or_else(|| casa_share.read_only || root.readonly());
    if root.readonly() && !read_only {
        return Err(AppError::bad_request(
            "selected host root is read-only; SMB share must also be read-only",
        ));
    }
    let guest_ok = body.guest_ok.unwrap_or(false);
    let browseable = body.browseable.unwrap_or(true);
    let share_name = body
        .target_share_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&casa_share.share_name)
        .to_string();
    let comment = body
        .comment
        .unwrap_or_else(|| format!("Imported from CasaOS share {}", casa_share.share_name));
    let resolved_str = resolved.to_string_lossy().into_owned();
    let spec = smb::validate_share_spec(&SmbShareSpec {
        share_name,
        path: resolved_str.clone(),
        comment,
        read_only,
        guest_ok,
        browseable,
        valid_users: body.valid_users,
    })
    .map_err(AppError::bad_request)?;

    let existing = load_smb_shares(state).await?;
    if existing
        .iter()
        .any(|s| s.share_name.eq_ignore_ascii_case(&spec.share_name))
    {
        return Err(AppError::conflict(format!(
            "SMB share '{}' already exists",
            spec.share_name
        )));
    }

    let enabled = body.enabled.unwrap_or(false);
    let id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::now_ms();
    let users_json = serde_json::to_string(&spec.valid_users).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "INSERT INTO smb_shares \
         (id, share_name, host_root_id, relative_path, resolved_path, comment, read_only, \
          guest_ok, browseable, valid_users_json, enabled, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&spec.share_name)
    .bind(&root.id)
    .bind(&relative_path)
    .bind(&resolved_str)
    .bind(&spec.comment)
    .bind(if spec.read_only { 1 } else { 0 })
    .bind(if spec.guest_ok { 1 } else { 0 })
    .bind(if spec.browseable { 1 } else { 0 })
    .bind(&users_json)
    .bind(if enabled { 1 } else { 0 })
    .bind(&admin.0.username)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot save imported SMB share: {e}")))?;

    let (applied, status, apply_warning) = if enabled {
        let mut proposed_specs = shares_to_specs(&existing);
        proposed_specs.push(spec.clone());
        try_apply_smb_specs(proposed_specs).await?
    } else {
        (false, fallback_smb_status(), None)
    };

    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.smb.import")
            .actor(&admin.0)
            .object("smb_share", &id)
            .success()
            .detail(format!(
                "Opt-in imported CasaOS SMB share '{}' -> {} (enabled={enabled}, smb.casa.conf untouched)",
                casa_share.share_name, resolved_str
            ))
            .ip(ip.as_string()),
    )
    .await;

    let shares = load_smb_shares(state).await?;
    let created = shares.into_iter().find(|s| s.id == id);
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "share": created,
            "sourceShare": casa_share,
            "applied": applied,
            "status": status,
            "applyWarning": apply_warning,
            "casaConfUntouched": true,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Tahap 5 step 2 — ownership transition, staged and gated (proposal §12)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct AdoptMountBody {
    #[serde(rename = "mountPoint")]
    mount_point: String,
}

/// POST /api/admin/storage/casaos/mounts/adopt — adopt an observed
/// CasaOS-owned mount as a RAST managed mount. No mount syscall happens;
/// only desired state is recorded (the Tahap 3 machinery keeps it from
/// then on). Refuses /DATA itself, non-CasaOS mounts, pseudo filesystems
/// and mounts without a filesystem UUID.
async fn adopt_casaos_mount(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<AdoptMountBody>,
) -> AppResult<Json<jobs::AdoptedMount>> {
    let adopted =
        jobs::adopt_casaos_mount(&state.db, &state.config, &body.mount_point, admin.0.id).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.mount.adopt")
            .actor(&admin.0)
            .object("mount", adopted.mount_point.clone())
            .success()
            .detail(format!(
                "CasaOS mount {} adopted as a RAST managed mount (uuid {})",
                adopted.mount_point, adopted.filesystem_uuid
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(adopted))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetachMountBody {
    mount_point: String,
    #[serde(default)]
    confirm: bool,
}

/// POST /api/admin/storage/casaos/mounts/detach — cancel adoption metadata,
/// not a disk unmount. CasaOS regains the report's default ownership; neither
/// the live mount nor CasaOS/data/container configuration is touched.
async fn detach_casaos_mount(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<DetachMountBody>,
) -> AppResult<Json<jobs::DetachedMount>> {
    if !body.confirm {
        return Err(AppError::bad_request(
            "explicit mount detach confirmation required",
        ));
    }
    let detached = jobs::detach_casaos_mount(&state.db, &body.mount_point).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.mount.detach")
            .actor(&admin.0)
            .object("mount", detached.mount_point.clone())
            .success()
            .detail(format!(
                "CasaOS mount adoption detached (removed metadata: {}); no unmount or data changes",
                detached.detached
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(detached))
}

/// POST /api/admin/storage/casaos/apps/{app}/adopt — explicitly register an
/// already-running CasaOS app as metadata only. No Docker lifecycle operation
/// runs; CasaOS remains responsible for containers until a separately tested
/// handover path exists.
async fn adopt_casaos_app_metadata(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(app): Path<String>,
) -> AppResult<Json<casaos::CasaAppImport>> {
    let mapping = load_casa_mapping(&state, &app).await?;
    let slug = crate::api::apps::slugify(&app);
    let imported = casaos::import_casa_app(
        &state.db,
        &app,
        &slug,
        &mapping.compose_path,
        &serde_json::to_value(&mapping)
            .map_err(|e| AppError::internal(format!("cannot serialize mapping: {e}")))?,
        &admin.0.username,
    )
    .await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.app.adopt.metadata")
            .actor(&admin.0)
            .object("casaos_app", app.clone())
            .success()
            .detail(format!(
                "Recorded {app} as metadata; CasaOS lifecycle retained"
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(imported))
}

/// POST /api/admin/storage/casaos/apps/{app}/import — record a CasaOS app's
/// Compose mapping as a metadata-only import. Nothing is started: the
/// record holds the mapping (environment values were already dropped by
/// the mapper) and the autostart decision stays with CasaOS until an
/// explicit handover.
async fn import_casaos_app(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(app): Path<String>,
) -> AppResult<Json<casaos::CasaAppImport>> {
    let mapping = load_casa_mapping(&state, &app).await?;
    let slug = crate::api::apps::slugify(&app);
    let imported = casaos::import_casa_app(
        &state.db,
        &app,
        &slug,
        &mapping.compose_path,
        &serde_json::to_value(&mapping)
            .map_err(|e| AppError::internal(format!("cannot serialize mapping: {e}")))?,
        &admin.0.username,
    )
    .await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.app.import")
            .actor(&admin.0)
            .object("casaos_app", app.clone())
            .success()
            .detail(format!(
                "CasaOS app {app} imported as metadata (slug {slug})"
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(imported))
}

/// GET /api/admin/storage/casaos/imports — all recorded app imports.
async fn list_casaos_imports(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Vec<casaos::CasaAppImport>>> {
    Ok(Json(casaos::list_imports(&state.db).await?))
}

/// DELETE /api/admin/storage/casaos/imports/{id} — delete an import record.
/// Metadata only; nothing running is touched.
async fn delete_casaos_import(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let deleted = casaos::delete_import(&state.db, &id).await?;
    if !deleted {
        return Err(AppError::NotFound("CasaOS import not found"));
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.app.import.delete")
            .actor(&admin.0)
            .object("casaos_import", id)
            .success()
            .detail("CasaOS import record deleted (metadata only)".to_string())
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
struct CasaConfirmBody {
    confirm: Option<bool>,
}

/// Port conflicts that involve one CasaOS app, from a fresh report.
fn app_port_conflicts(report: &casaos::CasaOsReport, app: &str) -> Vec<casaos::PortConflict> {
    let prefix = format!("{app}/");
    report
        .port_conflicts
        .iter()
        .filter(|c| c.users.iter().any(|u| u.starts_with(&prefix)))
        .cloned()
        .collect()
}

/// Missing mappings must not turn an unreadable native peer into "no conflict".
fn handover_mapping_complete(apps: &[casaos::CasaAppReport], app: &str) -> bool {
    apps.iter()
        .any(|entry| entry.app.name == app && entry.mapping.is_some())
        && apps.iter().all(|entry| {
            (entry.app.compose.is_none() && !entry.native_adoption_source)
                || entry.mapping.is_some()
        })
}

/// POST /api/admin/storage/casaos/imports/{id}/handover-autostart — record
/// that the autostart decision for one imported app moved from CasaOS to
/// RAST. Needs `confirm: true`, and refuses while the app's ports
/// conflict with RAST or another app. No container is started or stopped:
/// RAST has no autostart engine, so the handover is the operator's
/// attestation that CasaOS autostart for the app is off, and it is
/// reversible via `revert-autostart`.
async fn handover_autostart(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<CasaConfirmBody>,
) -> AppResult<Json<casaos::CasaAppImport>> {
    if !body.confirm.unwrap_or(false) {
        return Err(AppError::bad_request(
            "autostart handover requires confirm: true",
        ));
    }
    let Some(import) = casaos::get_import(&state.db, &id).await? else {
        return Err(AppError::NotFound("CasaOS import not found"));
    };
    if import.autostart_state != "casaos" {
        return Err(AppError::bad_request("autostart is already handed over"));
    }
    let managed = managed_mount_points(&state.db).await?;
    let report = casaos::build_report(&state.config, &state.docker, &managed).await;
    if !handover_mapping_complete(&report.apps, &import.app) {
        return Err(AppError::unavailable(
            "cannot verify autostart port conflicts while CasaOS source mappings are unavailable",
        ));
    }
    let conflicts = app_port_conflicts(&report, &import.app);
    if !conflicts.is_empty() {
        let ports: Vec<String> = conflicts
            .iter()
            .map(|c| format!("{}/{}", c.host_port, c.protocol))
            .collect();
        return Err(AppError::conflict(format!(
            "cannot hand over autostart while the app's ports conflict: {}",
            ports.join(", ")
        )));
    }
    let updated = casaos::set_autostart_state(&state.db, &id, "handed_over")
        .await?
        .ok_or(AppError::NotFound("CasaOS import not found"))?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.app.autostart.handover")
            .actor(&admin.0)
            .object("casaos_import", id)
            .success()
            .detail(format!(
                "Autostart for CasaOS app {} handed over to RAST (operator attests CasaOS autostart is off; no container was started or stopped)",
                import.app
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(updated))
}

/// POST /api/admin/storage/casaos/imports/{id}/revert-autostart — hand the
/// autostart decision for one imported app back to CasaOS. Needs
/// `confirm: true`. No container is started or stopped.
async fn revert_autostart(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<CasaConfirmBody>,
) -> AppResult<Json<casaos::CasaAppImport>> {
    if !body.confirm.unwrap_or(false) {
        return Err(AppError::bad_request(
            "autostart revert requires confirm: true",
        ));
    }
    let Some(import) = casaos::get_import(&state.db, &id).await? else {
        return Err(AppError::NotFound("CasaOS import not found"));
    };
    if import.autostart_state != "handed_over" {
        return Err(AppError::bad_request("autostart is not handed over"));
    }
    let updated = casaos::set_autostart_state(&state.db, &id, "casaos")
        .await?
        .ok_or(AppError::NotFound("CasaOS import not found"))?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("casaos.app.autostart.revert")
            .actor(&admin.0)
            .object("casaos_import", id)
            .success()
            .detail(format!(
                "Autostart for CasaOS app {} handed back to CasaOS",
                import.app
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(updated))
}

/// GET /api/admin/storage/casaos/removal-readiness — every gate for CasaOS
/// removal and its state. Readiness alone never authorises removal.
async fn casaos_removal_readiness(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<casaos::RemovalReadiness>> {
    let adopted = managed_mount_points(&state.db).await?;
    Ok(Json(
        casaos::removal_readiness(&state.db, &state.config, &state.docker, &adopted).await?,
    ))
}

#[derive(Debug, Deserialize)]
struct RemoveCasaOsBody {
    confirm: Option<bool>,
    typed: Option<String>,
}

/// POST /api/admin/storage/casaos/remove — the gated CasaOS removal. The
/// removal step itself is NOT implemented: the endpoint evaluates the
/// readiness gates and refuses (409 with the unmet gates) until all pass,
/// and even then refuses (503) because there is no verified /DATA backup
/// mechanism and no rollback path yet. Nothing is ever deleted here.
async fn remove_casaos(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<RemoveCasaOsBody>,
) -> AppResult<Json<serde_json::Value>> {
    let adopted = managed_mount_points(&state.db).await?;
    let readiness =
        casaos::removal_readiness(&state.db, &state.config, &state.docker, &adopted).await?;
    let confirmed = body.confirm.unwrap_or(false) && body.typed.as_deref() == Some("casaos");
    if !readiness.ready {
        let unmet: Vec<String> = readiness
            .gates
            .iter()
            .filter(|g| !g.satisfied)
            .map(|g| format!("{}: {}", g.id, g.detail))
            .collect();
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("casaos.remove.refused")
                .actor(&admin.0)
                .object("casaos", "casaos")
                .success()
                .detail(format!(
                    "CasaOS removal refused ({} unmet gates)",
                    unmet.len()
                ))
                .ip(ip.as_string()),
        )
        .await;
        return Err(AppError::conflict(format!(
            "CasaOS removal is refused: {}",
            unmet.join(" ")
        )));
    }
    if !confirmed {
        return Err(AppError::bad_request(
            "CasaOS removal requires confirm: true and typed: \"casaos\"",
        ));
    }
    Err(AppError::unavailable(
        "CasaOS removal is not implemented yet: the final removal step is pending a verified /DATA backup mechanism and a rollback path",
    ))
}

// ---------------------------------------------------------------------------
// Phase 4 — Disk SMART health & Safe Samba (SMB)
// ---------------------------------------------------------------------------

fn map_helper_error(err: HelperError) -> AppError {
    match err {
        HelperError::Unavailable(msg) => AppError::unavailable(msg),
        HelperError::Timeout => AppError::unavailable("storage helper timed out"),
        HelperError::Protocol(msg) => AppError::internal(msg),
        HelperError::Failed { code, message } => match code.as_str() {
            "tool_missing" => AppError::unavailable(message),
            "identity_conflict" | "mountpoint_conflict" => AppError::conflict(message),
            _ => AppError::bad_request(message),
        },
    }
}

/// GET /api/admin/storage/disks/{name}/smart — SMART health and counters for
/// one verified whole-disk block device (`sda`, `nvme0n1`, ...).
async fn disk_smart(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(name): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    safe_path::validate_component(&name)?;
    let inventory = host_storage::collect_inventory(&state.config);
    let device = inventory
        .devices
        .into_iter()
        .find(|d| d.name == name)
        .ok_or(AppError::NotFound("disk not found in live inventory"))?;
    let expected = DeviceIdentity {
        device_path: device.path,
        size_bytes: device.size_bytes,
        device_serial: device.serial,
    };
    let info = StorageHelperClient::default()
        .disk_smart(expected)
        .await
        .map_err(map_helper_error)?;
    Ok(Json(json!(info)))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SmbShareDto {
    id: String,
    share_name: String,
    host_root_id: String,
    root_label: String,
    root_status: String,
    relative_path: String,
    resolved_path: String,
    comment: String,
    read_only: bool,
    guest_ok: bool,
    browseable: bool,
    valid_users: Vec<String>,
    enabled: bool,
    created_at: i64,
    updated_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSmbShareBody {
    share_name: String,
    host_root_id: String,
    #[serde(default)]
    relative_path: String,
    #[serde(default)]
    comment: String,
    #[serde(default = "default_true")]
    read_only: bool,
    #[serde(default)]
    guest_ok: bool,
    #[serde(default = "default_true")]
    browseable: bool,
    #[serde(default)]
    valid_users: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSmbShareBody {
    comment: Option<String>,
    read_only: Option<bool>,
    guest_ok: Option<bool>,
    browseable: Option<bool>,
    valid_users: Option<Vec<String>>,
    enabled: Option<bool>,
}

fn default_true() -> bool {
    true
}

fn fallback_smb_status() -> SmbStatusInfo {
    let main_text = std::fs::read_to_string(smb::MAIN_SMB_CONF_PATH).unwrap_or_default();
    SmbStatusInfo {
        available: false,
        service_active: false,
        include_mode: smb::detect_include_mode(&main_text).to_string(),
        rast_conf_exists: std::path::Path::new(smb::RAST_SMB_CONF_PATH).exists(),
        casa_conf_exists: std::path::Path::new(smb::CASA_SMB_CONF_PATH).exists(),
        testparm_ok: false,
        testparm_error: Some("storage helper is off".into()),
    }
}

async fn load_smb_shares(state: &AppState) -> AppResult<Vec<SmbShareDto>> {
    let roots = host_storage::list_roots(&state.db, &state.config).await?;
    let root_map: std::collections::HashMap<String, HostRootDto> =
        roots.into_iter().map(|r| (r.id.clone(), r)).collect();

    let rows = sqlx::query(
        "SELECT id, share_name, host_root_id, relative_path, resolved_path, comment, \
         read_only, guest_ok, browseable, valid_users_json, enabled, created_at, updated_at \
         FROM smb_shares ORDER BY LOWER(share_name)",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot load SMB shares: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let root_id: String = row.get("host_root_id");
        let root = root_map.get(&root_id);
        let users_json: String = row.get("valid_users_json");
        let valid_users: Vec<String> = serde_json::from_str(&users_json).unwrap_or_default();
        out.push(SmbShareDto {
            id: row.get("id"),
            share_name: row.get("share_name"),
            host_root_id: root_id,
            root_label: root
                .map(|r| r.label.clone())
                .unwrap_or_else(|| "(missing root)".into()),
            root_status: root
                .map(|r| r.status.clone())
                .unwrap_or_else(|| "degraded".into()),
            relative_path: row.get("relative_path"),
            resolved_path: row.get("resolved_path"),
            comment: row.get("comment"),
            read_only: row.get::<i64, _>("read_only") != 0,
            guest_ok: row.get::<i64, _>("guest_ok") != 0,
            browseable: row.get::<i64, _>("browseable") != 0,
            valid_users,
            enabled: row.get::<i64, _>("enabled") != 0,
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        });
    }
    Ok(out)
}

fn shares_to_specs(shares: &[SmbShareDto]) -> Vec<SmbShareSpec> {
    shares
        .iter()
        .filter(|s| s.enabled)
        .map(|s| SmbShareSpec {
            share_name: s.share_name.clone(),
            path: s.resolved_path.clone(),
            comment: s.comment.clone(),
            read_only: s.read_only,
            guest_ok: s.guest_ok,
            browseable: s.browseable,
            valid_users: s.valid_users.clone(),
        })
        .collect()
}

async fn try_apply_smb_specs(
    specs: Vec<SmbShareSpec>,
) -> AppResult<(bool, SmbStatusInfo, Option<String>)> {
    let op_id = format!("smb-{}", uuid::Uuid::new_v4());
    match StorageHelperClient::default()
        .smb_apply_config(&op_id, specs)
        .await
    {
        Ok(status) => Ok((true, status, None)),
        Err(err) => Ok((false, fallback_smb_status(), Some(err.message()))),
    }
}

async fn audit_smb_change(
    state: &AppState,
    admin: &AdminUser,
    action: &str,
    id: &str,
    description: String,
    applied: bool,
    ip: String,
) {
    let log = AuditLog::new(action)
        .actor(&admin.0)
        .object("smb_share", id)
        .detail(if applied {
            description
        } else {
            format!("{description}; Samba apply failed, DB and live config may differ")
        })
        .ip(ip);
    audit::record_with_events(
        &state.db,
        &state.events,
        if applied {
            log.success()
        } else {
            log.failure()
        },
    )
    .await;
}

/// GET /api/admin/smb/status — Samba daemon, include mode, and helper status.
async fn smb_status(
    State(_state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<serde_json::Value>> {
    let client = StorageHelperClient::default();
    match client.smb_status().await {
        Ok(status) => Ok(Json(json!({
            "helperAvailable": true,
            "status": status,
        }))),
        Err(HelperError::Unavailable(msg)) => Ok(Json(json!({
            "helperAvailable": false,
            "helperError": msg,
            "status": fallback_smb_status(),
        }))),
        Err(err) => Err(map_helper_error(err)),
    }
}

/// GET /api/admin/smb/shares — all RAST-managed SMB shares.
async fn list_smb_shares(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<serde_json::Value>> {
    let shares = load_smb_shares(&state).await?;
    Ok(Json(json!({ "shares": shares })))
}

/// POST /api/admin/smb/shares — create a validated SMB share under an approved
/// registered host root and apply `/etc/samba/smb.rast.conf` if helper is on.
async fn create_smb_share(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<CreateSmbShareBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let root = host_storage::resolve_registered_root(&state.db, &body.host_root_id).await?;
    if root.readonly() && !body.read_only {
        return Err(AppError::bad_request(
            "selected host root is read-only; SMB share must also be read-only",
        ));
    }
    let rel = if body.relative_path.trim().is_empty() {
        "/"
    } else {
        body.relative_path.trim()
    };
    let resolved = host_storage::resolve_host_path(&root.base, rel)?;
    let meta = tokio::fs::symlink_metadata(&resolved)
        .await
        .map_err(|_| AppError::NotFound("target folder does not exist under host root"))?;
    if !meta.is_dir() {
        return Err(AppError::bad_request(
            "SMB share target must be a directory",
        ));
    }
    let resolved_str = resolved.to_string_lossy().into_owned();
    let spec = smb::validate_share_spec(&SmbShareSpec {
        share_name: body.share_name,
        path: resolved_str.clone(),
        comment: body.comment,
        read_only: body.read_only,
        guest_ok: body.guest_ok,
        browseable: body.browseable,
        valid_users: body.valid_users,
    })
    .map_err(AppError::bad_request)?;

    let existing = load_smb_shares(&state).await?;
    if existing
        .iter()
        .any(|s| s.share_name.eq_ignore_ascii_case(&spec.share_name))
    {
        return Err(AppError::conflict(format!(
            "SMB share '{}' already exists",
            spec.share_name
        )));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::now_ms();
    let users_json = serde_json::to_string(&spec.valid_users).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "INSERT INTO smb_shares \
         (id, share_name, host_root_id, relative_path, resolved_path, comment, read_only, \
          guest_ok, browseable, valid_users_json, enabled, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&spec.share_name)
    .bind(&root.id)
    .bind(rel)
    .bind(&resolved_str)
    .bind(&spec.comment)
    .bind(if spec.read_only { 1 } else { 0 })
    .bind(if spec.guest_ok { 1 } else { 0 })
    .bind(if spec.browseable { 1 } else { 0 })
    .bind(&users_json)
    .bind(if body.enabled { 1 } else { 0 })
    .bind(admin.0.id)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot save SMB share: {e}")))?;

    let mut proposed_specs = shares_to_specs(&existing);
    if body.enabled {
        proposed_specs.push(spec.clone());
    }
    let (applied, status, apply_warning) = try_apply_smb_specs(proposed_specs).await?;

    audit_smb_change(
        &state,
        &admin,
        "smb.share.create",
        &id,
        format!("Created SMB share {} -> {}", spec.share_name, resolved_str),
        applied,
        ip.as_string(),
    )
    .await;

    let shares = load_smb_shares(&state).await?;
    let created = shares.into_iter().find(|s| s.id == id);
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "share": created,
            "applied": applied,
            "status": status,
            "applyWarning": apply_warning,
        })),
    ))
}

/// PATCH /api/admin/smb/shares/{id} — update share policy and re-apply Samba config.
async fn update_smb_share(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<UpdateSmbShareBody>,
) -> AppResult<Json<serde_json::Value>> {
    let existing = load_smb_shares(&state).await?;
    let current = existing
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or(AppError::NotFound("SMB share not found"))?;

    let root = host_storage::resolve_registered_root(&state.db, &current.host_root_id).await?;
    let next_read_only = body.read_only.unwrap_or(current.read_only);
    if root.readonly() && !next_read_only {
        return Err(AppError::bad_request(
            "selected host root is read-only; SMB share must also be read-only",
        ));
    }
    let next_guest_ok = body.guest_ok.unwrap_or(current.guest_ok);
    let next_browseable = body.browseable.unwrap_or(current.browseable);
    let next_enabled = body.enabled.unwrap_or(current.enabled);
    let next_comment = body.comment.unwrap_or(current.comment);
    let next_users = body.valid_users.unwrap_or(current.valid_users);

    let spec = smb::validate_share_spec(&SmbShareSpec {
        share_name: current.share_name.clone(),
        path: current.resolved_path.clone(),
        comment: next_comment,
        read_only: next_read_only,
        guest_ok: next_guest_ok,
        browseable: next_browseable,
        valid_users: next_users,
    })
    .map_err(AppError::bad_request)?;

    let users_json = serde_json::to_string(&spec.valid_users).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "UPDATE smb_shares SET comment = ?, read_only = ?, guest_ok = ?, browseable = ?, \
         valid_users_json = ?, enabled = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&spec.comment)
    .bind(if spec.read_only { 1 } else { 0 })
    .bind(if spec.guest_ok { 1 } else { 0 })
    .bind(if spec.browseable { 1 } else { 0 })
    .bind(&users_json)
    .bind(if next_enabled { 1 } else { 0 })
    .bind(crate::db::now_ms())
    .bind(&id)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot update SMB share: {e}")))?;

    let mut proposed_specs = Vec::new();
    for s in &existing {
        if s.id == id {
            if next_enabled {
                proposed_specs.push(spec.clone());
            }
        } else if s.enabled {
            proposed_specs.push(SmbShareSpec {
                share_name: s.share_name.clone(),
                path: s.resolved_path.clone(),
                comment: s.comment.clone(),
                read_only: s.read_only,
                guest_ok: s.guest_ok,
                browseable: s.browseable,
                valid_users: s.valid_users.clone(),
            });
        }
    }
    let (applied, status, apply_warning) = try_apply_smb_specs(proposed_specs).await?;

    audit_smb_change(
        &state,
        &admin,
        "smb.share.update",
        &id,
        format!("Updated SMB share {}", spec.share_name),
        applied,
        ip.as_string(),
    )
    .await;

    let shares = load_smb_shares(&state).await?;
    let updated = shares.into_iter().find(|s| s.id == id);
    Ok(Json(json!({
        "share": updated,
        "applied": applied,
        "status": status,
        "applyWarning": apply_warning,
    })))
}

/// DELETE /api/admin/smb/shares/{id} — remove a RAST-managed SMB share and
/// re-apply `/etc/samba/smb.rast.conf` (never deletes host directory data).
async fn delete_smb_share(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let existing = load_smb_shares(&state).await?;
    let target = existing
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or(AppError::NotFound("SMB share not found"))?;
    sqlx::query("DELETE FROM smb_shares WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::internal(format!("cannot delete SMB share: {e}")))?;

    let remaining_specs: Vec<SmbShareSpec> = existing
        .iter()
        .filter(|s| s.id != id && s.enabled)
        .map(|s| SmbShareSpec {
            share_name: s.share_name.clone(),
            path: s.resolved_path.clone(),
            comment: s.comment.clone(),
            read_only: s.read_only,
            guest_ok: s.guest_ok,
            browseable: s.browseable,
            valid_users: s.valid_users.clone(),
        })
        .collect();
    let (applied, status, apply_warning) = try_apply_smb_specs(remaining_specs).await?;

    audit_smb_change(
        &state,
        &admin,
        "smb.share.delete",
        &id,
        format!("Removed SMB share {}", target.share_name),
        applied,
        ip.as_string(),
    )
    .await;

    Ok(Json(json!({
        "ok": true,
        "applied": applied,
        "status": status,
        "applyWarning": apply_warning,
    })))
}

/// POST /api/admin/smb/apply — render and apply `/etc/samba/smb.rast.conf`.
async fn apply_smb_config(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<serde_json::Value>> {
    let shares = load_smb_shares(&state).await?;
    let specs = shares_to_specs(&shares);
    smb::render_smb_rast_conf(&specs).map_err(AppError::bad_request)?;
    let op_id = format!("smb-{}", uuid::Uuid::new_v4());
    let status = StorageHelperClient::default()
        .smb_apply_config(&op_id, specs)
        .await
        .map_err(map_helper_error)?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("smb.config.apply")
            .actor(&admin.0)
            .object("smb", "smb.rast.conf")
            .success()
            .detail("Applied RAST SMB share configuration".to_string())
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true, "status": status })))
}

fn read_eligible_unix_users() -> Vec<String> {
    let Ok(text) = std::fs::read_to_string("/etc/passwd") else {
        return Vec::new();
    };
    let mut users = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        let username = parts[0];
        let Ok(uid) = parts[2].parse::<u32>() else {
            continue;
        };
        if (1000..60000).contains(&uid) && smb::validate_smb_username(username).is_ok() {
            users.push(username.to_string());
        }
    }
    users.sort();
    users
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertSmbAccountBody {
    username: String,
    password: String,
    #[serde(default)]
    note: String,
}

/// GET /api/admin/smb/accounts — Samba accounts configured through RAST plus
/// eligible local non-system Unix usernames (`1000 <= uid < 60000`).
async fn list_smb_accounts(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<serde_json::Value>> {
    let rows = sqlx::query(
        "SELECT username, note, enabled, updated_at FROM smb_accounts ORDER BY username",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot load SMB accounts: {e}")))?;

    let accounts: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "username": row.get::<String, _>("username"),
                "note": row.get::<String, _>("note"),
                "enabled": row.get::<i64, _>("enabled") != 0,
                "updatedAt": row.get::<i64, _>("updated_at"),
            })
        })
        .collect();

    Ok(Json(json!({
        "accounts": accounts,
        "eligibleUnixUsers": read_eligible_unix_users(),
    })))
}

/// POST /api/admin/smb/accounts — set a Samba password via helper stdin
/// (`smbpasswd -s -a`). Passwords are never persisted or logged.
async fn upsert_smb_account(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<UpsertSmbAccountBody>,
) -> AppResult<Json<serde_json::Value>> {
    let username = smb::validate_smb_username(&body.username).map_err(AppError::bad_request)?;
    if body.password.is_empty()
        || body.password.len() > 128
        || body.password.contains('\n')
        || body.password.contains('\r')
        || body.password.contains('\0')
    {
        return Err(AppError::bad_request(
            "password must be 1..128 characters without newline or NUL",
        ));
    }
    let op_id = format!("smb-pw-{}", uuid::Uuid::new_v4());
    StorageHelperClient::default()
        .smb_set_password(&op_id, &username, &body.password)
        .await
        .map_err(map_helper_error)?;

    let note = smb::sanitize_comment(&body.note);
    let now = crate::db::now_ms();
    sqlx::query(
        "INSERT INTO smb_accounts (username, note, enabled, updated_at) VALUES (?, ?, 1, ?) \
         ON CONFLICT(username) DO UPDATE SET note = excluded.note, enabled = 1, updated_at = excluded.updated_at",
    )
    .bind(&username)
    .bind(&note)
    .bind(now)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::internal(format!("cannot save SMB account record: {e}")))?;

    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("smb.account.upsert")
            .actor(&admin.0)
            .object("smb_account", &username)
            .success()
            .detail(format!("Configured SMB access for user {username}"))
            .ip(ip.as_string()),
    )
    .await;

    Ok(Json(json!({ "ok": true, "username": username })))
}

/// POST /api/admin/smb/accounts/{username}/disable — disable SMB login.
async fn disable_smb_account(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(username): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let username = smb::validate_smb_username(&username).map_err(AppError::bad_request)?;
    let op_id = format!("smb-dis-{}", uuid::Uuid::new_v4());
    StorageHelperClient::default()
        .smb_disable_user(&op_id, &username)
        .await
        .map_err(map_helper_error)?;

    sqlx::query("UPDATE smb_accounts SET enabled = 0, updated_at = ? WHERE username = ?")
        .bind(crate::db::now_ms())
        .bind(&username)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::internal(format!("cannot update SMB account record: {e}")))?;

    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("smb.account.disable")
            .actor(&admin.0)
            .object("smb_account", &username)
            .success()
            .detail(format!("Disabled SMB access for user {username}"))
            .ip(ip.as_string()),
    )
    .await;

    Ok(Json(json!({ "ok": true, "username": username })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthUser, Role};
    use crate::config::{Config, FileConfig};

    #[tokio::test]
    async fn casaos_native_metadata_mapping_without_worker_or_source_writes() {
        use crate::host_storage::protocol::CasaosSource;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("appdata");
        std::fs::create_dir_all(root.join("native-test/data")).unwrap();
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("rast-data")),
                storage_dir: Some(dir.path().join("rast-storage")),
                docker_enabled: Some(false),
                packages_check_interval_minutes: Some(0),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        let source = CasaosSource {
            compose: "name: native-test\nservices:\n  web:\n    image: busybox:1.37.0\n    ports: [\"18730:80\"]\n    volumes: [\"/DATA/AppData/native-test/data:/aux:ro\"]\n    environment:\n      PASSWORD: ${PASSWORD}\n".into(),
            dotenv: "PASSWORD=synthetic-secret-never-export\n".into(),
        };
        let mapping =
            crate::host_storage::casaos_mapping::map_native_source("native-test", &source).unwrap();
        assert_eq!(mapping.app, "native-test");
        assert_eq!(
            mapping.compose_path,
            "/var/lib/casaos/apps/native-test/docker-compose.yml"
        );
        assert_eq!(mapping.services[0].ports[0].host, 18730);
        assert_eq!(mapping.services[0].environment, ["PASSWORD"]);
        assert_eq!(
            mapping.services[0].volumes[0].source,
            "/DATA/AppData/native-test/data"
        );
        let mapped = serde_json::to_value(&mapping).unwrap();
        assert!(!mapped.to_string().contains("synthetic-secret-never-export"));
        let imported = casaos::import_casa_app(
            &state.db,
            "native-test",
            "native-test",
            &mapping.compose_path,
            &mapped,
            "admin",
        )
        .await
        .unwrap();
        assert_eq!(imported.autostart_state, "casaos");
        assert!(!root.join("native-test/compose.yaml").exists());
        assert!(!root.join("native-test/docker-compose.yml").exists());
        let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs")
            .fetch_one(&state.db)
            .await
            .unwrap();
        let apps: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM apps")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!((jobs, apps), (0, 0));
    }

    #[test]
    fn casaos_native_mapping_refuses_unsafe_or_unresolved_sources_without_leaking_them() {
        use crate::host_storage::{casaos_mapping::map_native_source, protocol::CasaosSource};
        let source = CasaosSource {
            compose: "name: native-test\nservices:\n  web:\n    image: busybox:1.37.0\n    ports: [\"${PORT}:80\"]\n".into(),
            dotenv: "PORT=18730\nPASSWORD=synthetic-secret-never-export\n".into(),
        };
        for app in ["native-test", "../outside"] {
            let error = map_native_source(app, &source).unwrap_err();
            assert!(matches!(error, AppError::BadRequest(_)));
            assert!(!error.to_string().contains("synthetic-secret-never-export"));
        }
    }

    #[test]
    fn casaos_handover_requires_complete_native_and_peer_mappings() {
        let entry = |name: &str, mapped: bool, native: bool| casaos::CasaAppReport {
            app: casaos::CasaAppDir {
                name: name.into(),
                path: format!("/DATA/AppData/{name}"),
                entries: 0,
                compose: None,
            },
            native_adoption_source: native,
            mapping: mapped.then(|| {
                casaos::map_compose(
                    &json!({"services": {"web": {"image": "busybox:1.37.0"}}}),
                    std::path::Path::new("/DATA/AppData").join(name).as_path(),
                )
            }),
            mapping_error: None,
            mapping_skipped: false,
        };
        assert!(handover_mapping_complete(
            &[entry("app", true, true), entry("data-only", false, false)],
            "app"
        ));
        assert!(!handover_mapping_complete(
            &[entry("app", false, true)],
            "app"
        ));
        assert!(!handover_mapping_complete(
            &[entry("app", true, true), entry("peer", false, true)],
            "app"
        ));
        assert!(!handover_mapping_complete(
            &[entry("app", true, true)],
            "missing"
        ));
    }

    #[tokio::test]
    async fn casaos_smb_import_stages_least_privilege_share_without_touching_casa_conf() {
        let dir = tempfile::tempdir().unwrap();
        let data_pool = dir.path().join("pool");
        let media = data_pool.join("Media");
        std::fs::create_dir_all(&media).unwrap();
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("rast-data")),
                storage_dir: Some(dir.path().join("rast-storage")),
                docker_enabled: Some(false),
                packages_check_interval_minutes: Some(0),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        let admin_row = crate::users::create(
            &state.db,
            &state.config,
            "admin",
            "AdminPass!1234",
            Role::Admin,
            None,
            None,
        )
        .await
        .unwrap();
        let admin = AdminUser(AuthUser {
            id: admin_row.id,
            username: admin_row.username,
            display_name: admin_row.display_name,
            role: Role::Admin,
            must_change_password: false,
            quota_bytes: admin_row.quota_bytes,
            session_id: "test".into(),
        });
        let ip = ClientIp("127.0.0.1".parse().unwrap());
        let canon_pool = std::fs::canonicalize(&data_pool).unwrap();
        let root_id = host_storage::insert_registered_root(
            &state.db,
            "Pool",
            &canon_pool,
            "read-write",
            admin_row.id,
        )
        .await
        .unwrap();

        let casa_conf = format!(
            "[Media]\npath = {}\nread only = no\nguest ok = yes\nforce user = root\n",
            media.display()
        );

        // Refuses importing without validUsers when guestOk defaults to false.
        let err = import_casaos_smb_share_from_text(
            &state,
            &admin,
            &ip,
            &casa_conf,
            ImportCasaSmbShareBody {
                casa_share_name: "Media".into(),
                host_root_id: root_id.clone(),
                target_share_name: None,
                comment: None,
                read_only: None,
                guest_ok: None,
                browseable: None,
                valid_users: vec![],
                enabled: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));

        // Succeeds with explicit validUsers, staging disabled by default (`enabled: false`).
        let (status, Json(res)) = import_casaos_smb_share_from_text(
            &state,
            &admin,
            &ip,
            &casa_conf,
            ImportCasaSmbShareBody {
                casa_share_name: "Media".into(),
                host_root_id: root_id,
                target_share_name: Some("MediaRast".into()),
                comment: None,
                read_only: Some(true),
                guest_ok: Some(false),
                browseable: Some(true),
                valid_users: vec!["ubuntu".into()],
                enabled: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(res["casaConfUntouched"], true);
        assert_eq!(res["applied"], false);
        assert_eq!(res["share"]["shareName"], "MediaRast");
        assert_eq!(res["share"]["relativePath"], "/Media");
        assert_eq!(res["share"]["guestOk"], false);
        assert_eq!(res["share"]["enabled"], false);
    }
}
