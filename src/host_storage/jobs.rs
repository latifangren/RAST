//! Storage operations (Tahap 3): the mount/unmount job journal and runner.
//!
//! A mount or unmount is a job, not a single request: the API creates a row
//! in `storage_operations` (`queued`), a background task runs it through
//! `queued → preflight → applying → verified → succeeded/failed`, and the UI
//! polls `GET /api/admin/storage/operations/{id}` for progress. Every state
//! change publishes a `storage.operation` event to administrators, and the
//! terminal outcome is audited with the actor, the target identity and the
//! operation id.
//!
//! The kernel mount table stays the source of truth: the runner verifies
//! every mount against `/proc/self/mountinfo` before claiming success, and
//! a restart marks any non-terminal operation `failed` ("interrupted by
//! restart") instead of silently resuming it.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

use crate::{
    audit::{self, AuditLog},
    error::{AppError, AppResult},
    events::EventBus,
    host_storage::{
        self, client::StorageHelperClient, collect_inventory, policy, read_mount_entries,
    },
    state::AppState,
};

/// One row of `storage_operations`, as the API returns it.
#[derive(Debug, Clone)]
pub struct OperationRow {
    pub id: String,
    pub actor_user_id: i64,
    pub operation: String,
    pub target_identity: String,
    pub request_summary: String,
    pub state: String,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub result_code: Option<String>,
    pub safe_error: Option<String>,
}

pub fn operation_json(row: &OperationRow) -> Value {
    json!({
        "id": row.id,
        "operation": row.operation,
        "targetIdentity": row.target_identity,
        "requestSummary": serde_json::from_str::<Value>(&row.request_summary)
            .unwrap_or(Value::String(row.request_summary.clone())),
        "state": row.state,
        "createdAt": row.created_at,
        "startedAt": row.started_at,
        "finishedAt": row.finished_at,
        "resultCode": row.result_code,
        "safeError": row.safe_error,
    })
}

fn row_from(row: &sqlx::sqlite::SqliteRow) -> OperationRow {
    OperationRow {
        id: row.get("id"),
        actor_user_id: row.get("actor_user_id"),
        operation: row.get("operation"),
        target_identity: row.get("target_identity"),
        request_summary: row.get("request_summary"),
        state: row.get("state"),
        created_at: row.get("created_at"),
        started_at: row.get("started_at"),
        finished_at: row.get("finished_at"),
        result_code: row.get("result_code"),
        safe_error: row.get("safe_error"),
    }
}

pub async fn get_operation(db: &SqlitePool, id: &str) -> AppResult<Option<OperationRow>> {
    let row = sqlx::query("SELECT * FROM storage_operations WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(|e| AppError::internal(format!("cannot load storage operation: {e}")))?;
    Ok(row.map(|r| row_from(&r)))
}

pub async fn list_operations(db: &SqlitePool, limit: i64) -> AppResult<Vec<OperationRow>> {
    let rows =
        sqlx::query("SELECT * FROM storage_operations ORDER BY created_at DESC, id DESC LIMIT ?")
            .bind(limit.clamp(1, 100))
            .fetch_all(db)
            .await
            .map_err(|e| AppError::internal(format!("cannot list storage operations: {e}")))?;
    Ok(rows.iter().map(row_from).collect())
}

/// Idempotency key for a mount/unmount request: the same request retried
/// finds the same operation instead of mounting twice.
pub fn idempotency_key(operation: &str, summary: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(operation.as_bytes());
    hasher.update(b"|");
    hasher.update(summary.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Create an operation row, returning it plus whether it is new (`true`)
/// or a live duplicate of the same request (`false`, idempotency hit).
pub async fn create_operation(
    db: &SqlitePool,
    actor_user_id: i64,
    operation: &str,
    target_identity: &str,
    request_summary: &Value,
) -> AppResult<(OperationRow, bool)> {
    let key = idempotency_key(operation, request_summary);
    if let Some(existing) = sqlx::query(
        "SELECT * FROM storage_operations WHERE idempotency_key = ? AND state NOT IN ('succeeded', 'failed', 'cancelled')",
    )
    .bind(&key)
    .fetch_optional(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot check storage operations: {e}")))?
    {
        return Ok((row_from(&existing), false));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::now_ms();
    // A terminal row keeps its key as history; a retry after failure gets a
    // suffixed key so the UNIQUE constraint never blocks a new attempt.
    let terminal: Option<String> = sqlx::query_scalar(
        "SELECT id FROM storage_operations WHERE idempotency_key = ? AND state IN ('succeeded', 'failed', 'cancelled') LIMIT 1",
    )
    .bind(&key)
    .fetch_optional(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot check storage operations: {e}")))?;
    let key = if terminal.is_some() {
        format!("{key}:{}", &id[..8])
    } else {
        key
    };
    sqlx::query(
        "INSERT INTO storage_operations \
         (id, actor_user_id, operation, target_identity, request_summary, state, idempotency_key, created_at) \
         VALUES (?, ?, ?, ?, ?, 'queued', ?, ?)",
    )
    .bind(&id)
    .bind(actor_user_id)
    .bind(operation)
    .bind(target_identity)
    .bind(request_summary.to_string())
    .bind(&key)
    .bind(now)
    .execute(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot create storage operation: {e}")))?;
    Ok((
        OperationRow {
            id,
            actor_user_id,
            operation: operation.to_string(),
            target_identity: target_identity.to_string(),
            request_summary: request_summary.to_string(),
            state: "queued".to_string(),
            created_at: now,
            started_at: None,
            finished_at: None,
            result_code: None,
            safe_error: None,
        },
        true,
    ))
}

async fn set_state(
    db: &SqlitePool,
    events: &EventBus,
    id: &str,
    state: &str,
    result_code: Option<&str>,
    safe_error: Option<&str>,
) {
    let now = crate::db::now_ms();
    let started = if state == "preflight" {
        Some(now)
    } else {
        None
    };
    let finished = matches!(state, "succeeded" | "failed" | "cancelled").then_some(now);
    let _ = sqlx::query(
        "UPDATE storage_operations SET state = ?, \
         started_at = COALESCE(started_at, ?), finished_at = ?, \
         result_code = ?, safe_error = ? WHERE id = ?",
    )
    .bind(state)
    .bind(started)
    .bind(finished)
    .bind(result_code)
    .bind(safe_error)
    .bind(id)
    .execute(db)
    .await;
    if let Ok(Some(row)) = get_operation(db, id).await {
        events.publish_admin("storage.operation", operation_json(&row));
    }
}

async fn fail_operation(db: &SqlitePool, events: &EventBus, id: &str, code: &str, message: &str) {
    set_state(db, events, id, "failed", Some(code), Some(message)).await;
}

/// Audit a terminal operation outcome. The runner has only the actor id, so
/// it resolves the username from the users table; a missing account still
/// audits under its id.
async fn audit_outcome(
    state: &AppState,
    actor_user_id: i64,
    operation: &str,
    operation_id: &str,
    target: &str,
    success: bool,
    detail: &str,
) {
    let username: Option<String> = sqlx::query_scalar("SELECT username FROM users WHERE id = ?")
        .bind(actor_user_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    let mut log = AuditLog::new(format!("hoststorage.{operation}"))
        .object("storage_operation", operation_id)
        .path(target)
        .detail(detail);
    log.user_id = Some(actor_user_id);
    if let Some(username) = username {
        log.username = username;
    }
    if success {
        log = log.success();
    } else {
        log = log.failure();
    }
    audit::record_with_events(&state.db, &state.events, log).await;
}

/// The validated mount request, as stored in `request_summary`.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct MountRequestBody {
    #[serde(rename = "filesystemUuid")]
    pub filesystem_uuid: String,
    #[serde(rename = "mountPoint")]
    pub mount_point: String,
    #[serde(rename = "readOnly", default = "default_read_only")]
    pub read_only: bool,
    #[serde(default)]
    pub options: Vec<String>,
    /// Filesystem type, filled in by preflight from the live inventory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
}

fn default_read_only() -> bool {
    true
}

impl MountRequestBody {
    pub fn summary(&self) -> Value {
        json!({
            "filesystemUuid": self.filesystem_uuid,
            "mountPoint": self.mount_point,
            "filesystem": self.filesystem.clone().unwrap_or_default(),
            "readOnly": self.read_only,
            "options": self.options,
        })
    }
}

/// Find a partition by filesystem UUID in the live inventory.
fn find_partition(
    inventory: &host_storage::InventoryDto,
    uuid: &str,
) -> Option<(host_storage::DeviceDto, host_storage::PartitionDto)> {
    for device in &inventory.devices {
        for partition in &device.partitions {
            if partition.uuid.as_deref() == Some(uuid) {
                return Some((device.clone(), partition.clone()));
            }
        }
    }
    None
}

/// Canonical device path for a UUID, when the by-uuid link exists.
fn device_path_for(uuid: &str) -> Option<std::path::PathBuf> {
    std::fs::canonicalize(format!("/dev/disk/by-uuid/{uuid}")).ok()
}

/// Is `source` (a mountinfo source spelling) the same block device as
/// `device`? Compares canonical paths, then device numbers.
fn same_source(source: &str, device: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if source == device.to_string_lossy() {
        return true;
    }
    let Ok(left) = std::fs::metadata(source) else {
        return false;
    };
    let Ok(right) = std::fs::metadata(device) else {
        return false;
    };
    left.dev() == right.dev() && left.rdev() == right.rdev()
}

/// A managed mount row to record (desired state `mounted`).
struct ManagedMountRecord<'a> {
    filesystem_uuid: &'a str,
    partition_uuid: Option<&'a str>,
    device_wwn: Option<&'a str>,
    last_device_path: &'a str,
    mount_point: &'a str,
    filesystem_type: &'a str,
    mount_options: &'a Value,
    created_by: i64,
}

async fn upsert_managed_mount(db: &SqlitePool, record: ManagedMountRecord<'_>) -> AppResult<()> {
    let now = crate::db::now_ms();
    sqlx::query(
        "INSERT INTO managed_mounts \
         (id, filesystem_uuid, partition_uuid, device_wwn, last_device_path, mount_point, filesystem_type, mount_options, desired_state, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'mounted', ?, ?, ?) \
         ON CONFLICT(mount_point) DO UPDATE SET \
         filesystem_uuid = excluded.filesystem_uuid, partition_uuid = excluded.partition_uuid, \
         device_wwn = excluded.device_wwn, last_device_path = excluded.last_device_path, \
         filesystem_type = excluded.filesystem_type, mount_options = excluded.mount_options, \
         desired_state = 'mounted', updated_at = excluded.updated_at",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(record.filesystem_uuid)
    .bind(record.partition_uuid)
    .bind(record.device_wwn)
    .bind(record.last_device_path)
    .bind(record.mount_point)
    .bind(record.filesystem_type)
    .bind(record.mount_options.to_string())
    .bind(record.created_by)
    .bind(now)
    .bind(now)
    .execute(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot record managed mount: {e}")))?;
    Ok(())
}

async fn set_managed_error(db: &SqlitePool, mount_point: &str, error: Option<&str>) {
    let _ = sqlx::query(
        "UPDATE managed_mounts SET last_error = ?, updated_at = ? WHERE mount_point = ?",
    )
    .bind(error)
    .bind(crate::db::now_ms())
    .bind(mount_point)
    .execute(db)
    .await;
}

async fn set_managed_desired(db: &SqlitePool, mount_point: &str, desired: &str) {
    let _ = sqlx::query(
        "UPDATE managed_mounts SET desired_state = ?, updated_at = ? WHERE mount_point = ?",
    )
    .bind(desired)
    .bind(crate::db::now_ms())
    .bind(mount_point)
    .execute(db)
    .await;
}

/// Run a mount operation to its terminal state. Never panics; every failure
/// lands in the journal with a safe error.
pub async fn run_mount_job(state: AppState, operation_id: String) {
    let db = &state.db;
    let events = &state.events;
    let Some(op) = get_operation(db, &operation_id).await.ok().flatten() else {
        return;
    };
    let request: MountRequestBody = match serde_json::from_str(&op.request_summary) {
        Ok(request) => request,
        Err(_) => {
            fail_operation(
                db,
                events,
                &operation_id,
                "helper_error",
                "stored mount request is invalid",
            )
            .await;
            return;
        }
    };
    let target = format!("{} at {}", request.filesystem_uuid, request.mount_point);

    set_state(db, events, &operation_id, "preflight", None, None).await;

    // Preflight: the live inventory is the input, not the request's word.
    let inventory = collect_inventory(&state.config);
    let Some((device, partition)) = find_partition(&inventory, &request.filesystem_uuid) else {
        fail_operation(
            db,
            events,
            &operation_id,
            "identity_conflict",
            "no device with that filesystem UUID",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "preflight: device not found",
        )
        .await;
        return;
    };
    let filesystem = match partition.filesystem.clone() {
        Some(filesystem) if policy::SUPPORTED_FILESYSTEMS.contains(&filesystem.as_str()) => {
            filesystem
        }
        Some(filesystem) => {
            fail_operation(
                db,
                events,
                &operation_id,
                "filesystem_unsupported",
                &format!("filesystem not supported for mounting: {filesystem}"),
            )
            .await;
            audit_outcome(
                &state,
                op.actor_user_id,
                "mount",
                &operation_id,
                &target,
                false,
                "preflight: filesystem unsupported",
            )
            .await;
            return;
        }
        None => {
            fail_operation(
                db,
                events,
                &operation_id,
                "identity_conflict",
                "device has no filesystem",
            )
            .await;
            audit_outcome(
                &state,
                op.actor_user_id,
                "mount",
                &operation_id,
                &target,
                false,
                "preflight: no filesystem",
            )
            .await;
            return;
        }
    };
    if policy::validate_mount_point(&request.mount_point).is_err() {
        fail_operation(
            db,
            events,
            &operation_id,
            "mountpoint_conflict",
            "mount point is not a managed mountpoint",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "preflight: mountpoint rejected",
        )
        .await;
        return;
    }
    let mounts = read_mount_entries();
    if policy::is_mountpoint(&mounts, std::path::Path::new(&request.mount_point)) {
        fail_operation(
            db,
            events,
            &operation_id,
            "mountpoint_conflict",
            "mount point is already a mountpoint",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "preflight: mountpoint busy",
        )
        .await;
        return;
    }
    if let Some(device_path) = device_path_for(&request.filesystem_uuid) {
        if mounts.iter().any(|m| same_source(&m.source, &device_path)) {
            fail_operation(
                db,
                events,
                &operation_id,
                "device_busy",
                "device is already mounted",
            )
            .await;
            audit_outcome(
                &state,
                op.actor_user_id,
                "mount",
                &operation_id,
                &target,
                false,
                "preflight: device already mounted",
            )
            .await;
            return;
        }
    }
    // A live managed row for this mountpoint with a *different* filesystem,
    // or for this filesystem at a *different* mountpoint, blocks the job.
    // The same UUID at the same mountpoint is a retry of the same desired
    // mount, and the observed-mounted checks above already covered it.
    let clash: Option<String> = sqlx::query_scalar(
        "SELECT mount_point FROM managed_mounts WHERE desired_state = 'mounted' \
         AND ((mount_point = ? AND filesystem_uuid IS NOT ?) OR (filesystem_uuid = ? AND mount_point <> ?)) LIMIT 1",
    )
    .bind(&request.mount_point)
    .bind(&request.filesystem_uuid)
    .bind(&request.filesystem_uuid)
    .bind(&request.mount_point)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    if let Some(clash) = clash {
        fail_operation(
            db,
            events,
            &operation_id,
            "mountpoint_conflict",
            &format!("{clash} is already a managed mount for a different filesystem"),
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "preflight: managed mount exists",
        )
        .await;
        return;
    }
    let client = StorageHelperClient::default();
    if !client.available().await {
        fail_operation(
            db,
            events,
            &operation_id,
            "helper_unavailable",
            "storage helper is not running; start it with `sudo rast storage enable`",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "preflight: helper unavailable",
        )
        .await;
        return;
    }

    set_state(db, events, &operation_id, "applying", None, None).await;
    let mount_options = json!({
        "readOnly": request.read_only,
        "options": request.options,
    });
    if let Err(e) = upsert_managed_mount(
        db,
        ManagedMountRecord {
            filesystem_uuid: &request.filesystem_uuid,
            partition_uuid: partition.part_uuid.as_deref(),
            device_wwn: device.wwn.as_deref(),
            last_device_path: &partition.path,
            mount_point: &request.mount_point,
            filesystem_type: &filesystem,
            mount_options: &mount_options,
            created_by: op.actor_user_id,
        },
    )
    .await
    {
        fail_operation(
            db,
            events,
            &operation_id,
            "helper_error",
            &format!("cannot record managed mount: {e}"),
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "applying: managed mount record failed",
        )
        .await;
        return;
    }
    let mounted = client
        .mount_existing(
            &operation_id,
            &request.filesystem_uuid,
            &request.mount_point,
            &filesystem,
            request.read_only,
            &request.options,
        )
        .await;
    let mounted = match mounted {
        Ok(mounted) => mounted,
        Err(e) => {
            set_managed_error(db, &request.mount_point, Some(&e.message())).await;
            fail_operation(db, events, &operation_id, e.code(), &e.message()).await;
            audit_outcome(
                &state,
                op.actor_user_id,
                "mount",
                &operation_id,
                &target,
                false,
                &format!("applying: {}", e.message()),
            )
            .await;
            return;
        }
    };

    set_state(db, events, &operation_id, "verified", None, None).await;
    // Verify against the mount table: the mountpoint must be there, with
    // the source the helper reported.
    let after = read_mount_entries();
    let verified = after.iter().any(|m| {
        m.mount_point == request.mount_point
            && m.fs_type == filesystem
            && same_source(&m.source, std::path::Path::new(&mounted.source))
    });
    if !verified {
        set_managed_error(db, &request.mount_point, Some("mount verification failed")).await;
        fail_operation(
            db,
            events,
            &operation_id,
            "helper_error",
            "mount succeeded but verification against the mount table failed",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "mount",
            &operation_id,
            &target,
            false,
            "verified: mount table mismatch",
        )
        .await;
        return;
    }
    set_managed_error(db, &request.mount_point, None).await;
    set_state(db, events, &operation_id, "succeeded", Some("ok"), None).await;
    // The mounted volume becomes a Host Files root, with the mode matching
    // the mount (read-only mounts stay read-only). A root the admin already
    // registered for this path is left alone.
    let mode = if request.read_only {
        "read-only"
    } else {
        "read-write"
    };
    let label = std::path::Path::new(&request.mount_point)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| request.mount_point.clone());
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM host_roots WHERE path = ?")
        .bind(&request.mount_point)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();
    if existing.is_none() {
        let _ = host_storage::insert_registered_root(
            db,
            &label,
            std::path::Path::new(&request.mount_point),
            mode,
            op.actor_user_id,
        )
        .await;
    }
    audit_outcome(
        &state,
        op.actor_user_id,
        "mount",
        &operation_id,
        &target,
        true,
        &format!(
            "mounted {} at {} ({})",
            filesystem,
            request.mount_point,
            if request.read_only { "ro" } else { "rw" }
        ),
    )
    .await;
}

/// Run an unmount operation to its terminal state.
pub async fn run_unmount_job(state: AppState, operation_id: String) {
    let db = &state.db;
    let events = &state.events;
    let Some(op) = get_operation(db, &operation_id).await.ok().flatten() else {
        return;
    };
    let request: MountRequestBody = match serde_json::from_str(&op.request_summary) {
        Ok(request) => request,
        Err(_) => {
            fail_operation(
                db,
                events,
                &operation_id,
                "helper_error",
                "stored unmount request is invalid",
            )
            .await;
            return;
        }
    };
    let target = format!("{} at {}", request.filesystem_uuid, request.mount_point);

    set_state(db, events, &operation_id, "preflight", None, None).await;
    let mounts = read_mount_entries();
    let mount_point = std::path::Path::new(&request.mount_point);
    if !policy::is_mountpoint(&mounts, mount_point) {
        fail_operation(
            db,
            events,
            &operation_id,
            "not_mounted",
            "mount point is not mounted",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "unmount",
            &operation_id,
            &target,
            false,
            "preflight: not mounted",
        )
        .await;
        return;
    }
    let children = policy::child_mounts(&mounts, mount_point);
    if !children.is_empty() {
        fail_operation(
            db,
            events,
            &operation_id,
            "mount_in_use",
            &format!(
                "{} mounted filesystem(s) below this mountpoint; unmount those first",
                children.len()
            ),
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "unmount",
            &operation_id,
            &target,
            false,
            "preflight: child mounts present",
        )
        .await;
        return;
    }
    if policy::covers_rast_dir(
        mount_point,
        &state.config.data_dir,
        &state.config.storage_dir,
    ) {
        fail_operation(
            db,
            events,
            &operation_id,
            "mount_in_use",
            "RAST data lives under this mountpoint",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "unmount",
            &operation_id,
            &target,
            false,
            "preflight: RAST data under mountpoint",
        )
        .await;
        return;
    }
    let client = StorageHelperClient::default();
    if !client.available().await {
        fail_operation(
            db,
            events,
            &operation_id,
            "helper_unavailable",
            "storage helper is not running; start it with `sudo rast storage enable`",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "unmount",
            &operation_id,
            &target,
            false,
            "preflight: helper unavailable",
        )
        .await;
        return;
    }

    set_state(db, events, &operation_id, "applying", None, None).await;
    if let Err(e) = client
        .unmount(
            &operation_id,
            &request.filesystem_uuid,
            &request.mount_point,
        )
        .await
    {
        set_managed_error(db, &request.mount_point, Some(&e.message())).await;
        fail_operation(db, events, &operation_id, e.code(), &e.message()).await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "unmount",
            &operation_id,
            &target,
            false,
            &format!("applying: {}", e.message()),
        )
        .await;
        return;
    }

    set_state(db, events, &operation_id, "verified", None, None).await;
    let after = read_mount_entries();
    if policy::is_mountpoint(&after, mount_point) {
        set_managed_error(
            db,
            &request.mount_point,
            Some("unmount verification failed"),
        )
        .await;
        fail_operation(
            db,
            events,
            &operation_id,
            "helper_error",
            "unmount succeeded but the mountpoint is still mounted",
        )
        .await;
        audit_outcome(
            &state,
            op.actor_user_id,
            "unmount",
            &operation_id,
            &target,
            false,
            "verified: mountpoint still mounted",
        )
        .await;
        return;
    }
    set_managed_desired(db, &request.mount_point, "unmounted").await;
    set_managed_error(db, &request.mount_point, None).await;
    set_state(db, events, &operation_id, "succeeded", Some("ok"), None).await;
    // Drop the auto-created Host Files root for this mount (a root the
    // admin registered by hand for the same path is the same capability, so
    // it goes too — re-registering it is one click).
    let _ = sqlx::query("DELETE FROM host_roots WHERE path = ? AND filesystem_uuid = ?")
        .bind(&request.mount_point)
        .bind(&request.filesystem_uuid)
        .execute(db)
        .await;
    audit_outcome(
        &state,
        op.actor_user_id,
        "unmount",
        &operation_id,
        &target,
        true,
        &format!("unmounted {}", request.mount_point),
    )
    .await;
}

/// Startup reconciliation (proposal §9): stale operations fail closed, and
/// desired mounts are brought back when their device is present and the
/// helper answers. Never formats, repairs or deletes anything.
pub async fn reconcile_on_startup(state: AppState) {
    let db = &state.db;
    let events = &state.events;
    let now = crate::db::now_ms();
    let stale: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM storage_operations WHERE state IN ('queued', 'preflight', 'awaiting_confirmation', 'applying', 'verified')",
    )
    .fetch_all(db)
    .await
    .unwrap_or_default();
    for id in &stale {
        let _ = sqlx::query(
            "UPDATE storage_operations SET state = 'failed', finished_at = ?, result_code = 'interrupted', safe_error = 'interrupted by restart' WHERE id = ?",
        )
        .bind(now)
        .bind(id)
        .execute(db)
        .await;
        if let Ok(Some(row)) = get_operation(db, id).await {
            events.publish_admin("storage.operation", operation_json(&row));
        }
    }
    if !stale.is_empty() {
        tracing::warn!(
            count = stale.len(),
            "storage operations interrupted by restart were marked failed"
        );
    }

    let rows = sqlx::query(
        "SELECT filesystem_uuid, mount_point, filesystem_type, mount_options, created_by \
         FROM managed_mounts WHERE desired_state = 'mounted'",
    )
    .fetch_all(db)
    .await
    .unwrap_or_default();
    if rows.is_empty() {
        return;
    }
    let inventory = collect_inventory(&state.config);
    let mounts = read_mount_entries();
    for row in rows {
        let uuid: Option<String> = row.get("filesystem_uuid");
        let mount_point: String = row.get("mount_point");
        let Some(uuid) = uuid else { continue };
        let observed = mounts.iter().any(|m| {
            m.mount_point == mount_point
                && device_path_for(&uuid).is_some_and(|d| same_source(&m.source, &d))
        });
        if observed {
            set_managed_error(db, &mount_point, None).await;
            continue;
        }
        if find_partition(&inventory, &uuid).is_none() {
            set_managed_error(db, &mount_point, Some("device unavailable")).await;
            tracing::warn!(mount_point = %mount_point, "managed mount device is missing; leaving it degraded");
            continue;
        }
        // Device is present but not mounted: re-run the mount as a job,
        // with the options the managed row recorded.
        let stored: Value =
            serde_json::from_str(&row.get::<String, _>("mount_options")).unwrap_or(json!({}));
        let summary = json!({
            "filesystemUuid": uuid,
            "mountPoint": mount_point,
            "filesystem": row.get::<String, _>("filesystem_type"),
            "readOnly": stored.get("readOnly").and_then(Value::as_bool).unwrap_or(true),
            "options": stored.get("options").cloned().unwrap_or(json!([])),
        });
        let created_by: i64 = row.get("created_by");
        if let Ok((op, _created)) = create_operation(db, created_by, "mount", &uuid, &summary).await
        {
            tokio::spawn(run_mount_job(state.clone(), op.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idempotency_key_is_stable_for_the_same_request() {
        let summary = json!({"filesystemUuid": "u", "mountPoint": "/mnt/a"});
        assert_eq!(
            idempotency_key("mount", &summary),
            idempotency_key("mount", &summary)
        );
        assert_ne!(
            idempotency_key("mount", &summary),
            idempotency_key("unmount", &summary)
        );
    }

    #[test]
    fn mount_request_defaults_to_read_only() {
        let body: MountRequestBody =
            serde_json::from_str(r#"{"filesystemUuid":"u","mountPoint":"/mnt/a"}"#).unwrap();
        assert!(body.read_only);
        assert!(body.options.is_empty());
    }
}
