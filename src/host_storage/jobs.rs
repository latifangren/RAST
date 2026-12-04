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

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

use crate::{
    audit::{self, AuditLog},
    config::Config,
    error::{AppError, AppResult},
    events::EventBus,
    host_storage::{
        self, client::StorageHelperClient, collect_inventory, policy, read_mount_entries,
    },
    state::AppState,
};

// Serialize ownership changes with the startup snapshot. Otherwise a detach
// could delete a row after reconciliation read it but before it queues a remount.
static MOUNT_OWNERSHIP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

/// A partition target as the API client names it: the disk path and
/// partition number from the live inventory, plus the identity fields the
/// server re-checks at preflight. The helper re-checks them again from
/// the disk itself.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PartitionTargetBody {
    #[serde(rename = "devicePath")]
    pub device_path: String,
    #[serde(rename = "partitionNumber")]
    pub partition_number: u32,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    #[serde(rename = "partUuid", default)]
    pub part_uuid: Option<String>,
    #[serde(rename = "filesystemUuid", default)]
    pub filesystem_uuid: Option<String>,
    #[serde(rename = "deviceSerial", default)]
    pub device_serial: Option<String>,
}

impl PartitionTargetBody {
    pub fn identity(&self) -> crate::host_storage::protocol::PartitionIdentity {
        crate::host_storage::protocol::PartitionIdentity {
            device_path: self.device_path.clone(),
            partition_number: self.partition_number,
            size_bytes: self.size_bytes,
            part_uuid: self.part_uuid.clone(),
            filesystem_uuid: self.filesystem_uuid.clone(),
            device_serial: self.device_serial.clone(),
        }
    }

    pub fn target_identity(&self) -> String {
        format!("{} partition {}", self.device_path, self.partition_number)
    }

    pub fn summary(&self) -> Value {
        json!({
            "devicePath": self.device_path,
            "partitionNumber": self.partition_number,
            "sizeBytes": self.size_bytes,
            "partUuid": self.part_uuid,
            "filesystemUuid": self.filesystem_uuid,
            "deviceSerial": self.device_serial,
        })
    }
}

/// A format request, as stored in `request_summary`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FormatRequestBody {
    pub target: PartitionTargetBody,
    pub filesystem: String,
    #[serde(default)]
    pub label: Option<String>,
}

impl FormatRequestBody {
    pub fn summary(&self) -> Value {
        json!({
            "target": self.target.summary(),
            "filesystem": self.filesystem,
            "label": self.label,
        })
    }
}

/// A partition-create request, as stored in `request_summary`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PartitionCreateRequestBody {
    #[serde(rename = "devicePath")]
    pub device_path: String,
    #[serde(rename = "deviceSizeBytes")]
    pub device_size_bytes: u64,
    #[serde(rename = "deviceSerial", default)]
    pub device_serial: Option<String>,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
}

impl PartitionCreateRequestBody {
    pub fn identity(&self) -> crate::host_storage::protocol::DeviceIdentity {
        crate::host_storage::protocol::DeviceIdentity {
            device_path: self.device_path.clone(),
            size_bytes: self.device_size_bytes,
            device_serial: self.device_serial.clone(),
        }
    }

    pub fn summary(&self) -> Value {
        json!({
            "devicePath": self.device_path,
            "deviceSizeBytes": self.device_size_bytes,
            "deviceSerial": self.device_serial,
            "sizeBytes": self.size_bytes,
        })
    }
}

/// A partition-delete request, as stored in `request_summary`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PartitionDeleteRequestBody {
    pub target: PartitionTargetBody,
}

impl PartitionDeleteRequestBody {
    pub fn summary(&self) -> Value {
        json!({ "target": self.target.summary() })
    }
}

// ---------------------------------------------------------------------------
// Tahap 4 — destructive operations: preview + typed confirmation + step-up
// ---------------------------------------------------------------------------

/// How long a destructive operation waits for its typed confirmation
/// (15 minutes). After that the token is dead and the operation must be
/// created again from a fresh preview.
pub const CONFIRMATION_TTL_SECS: i64 = 900;

/// A fresh one-shot confirmation token. Two UUIDs (244 bits) — no new
/// dependency, far more entropy than a 15-minute token needs. Only its
/// SHA-256 hash is stored; the token itself is shown to the administrator
/// once, at creation time.
pub fn new_confirmation_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// SHA-256 hex of a confirmation token, as stored in `confirmation_hash`.
pub fn confirmation_hash(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Constant-time comparison, so a wrong token leaks nothing about the
/// stored hash through timing.
fn ct_equal(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

pub fn confirmation_expired(created_at_ms: i64, now_ms: i64) -> bool {
    now_ms - created_at_ms > CONFIRMATION_TTL_SECS * 1000
}

/// Create a destructive operation in `awaiting_confirmation`, returning
/// the row, whether it is new, and — only for a new row — the one-shot
/// confirmation token. A live duplicate returns the existing row with an
/// empty token: the token was already shown when the first request was
/// created, and only its hash is stored.
pub async fn create_awaiting_operation(
    db: &SqlitePool,
    actor_user_id: i64,
    operation: &str,
    target_identity: &str,
    request_summary: &Value,
) -> AppResult<(OperationRow, bool, String)> {
    let key = idempotency_key(operation, request_summary);
    if let Some(existing) = sqlx::query(
        "SELECT * FROM storage_operations WHERE idempotency_key = ? AND state NOT IN ('succeeded', 'failed', 'cancelled')",
    )
    .bind(&key)
    .fetch_optional(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot check storage operations: {e}")))?
    {
        return Ok((row_from(&existing), false, String::new()));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::now_ms();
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
    let token = new_confirmation_token();
    let hash = confirmation_hash(&token);
    sqlx::query(
        "INSERT INTO storage_operations \
         (id, actor_user_id, operation, target_identity, request_summary, state, idempotency_key, confirmation_hash, created_at) \
         VALUES (?, ?, ?, ?, ?, 'awaiting_confirmation', ?, ?, ?)",
    )
    .bind(&id)
    .bind(actor_user_id)
    .bind(operation)
    .bind(target_identity)
    .bind(request_summary.to_string())
    .bind(&key)
    .bind(&hash)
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
            state: "awaiting_confirmation".to_string(),
            created_at: now,
            started_at: None,
            finished_at: None,
            result_code: None,
            safe_error: None,
        },
        true,
        token,
    ))
}

/// Confirm an `awaiting_confirmation` operation: the token must match its
/// stored hash, the operation must belong to the confirming administrator,
/// and it must still be inside its 15-minute window. On success the row
/// moves to `queued` and the token is cleared (one-shot); the caller
/// spawns the runner. The step-up check (TOTP or password) happens in the
/// API layer, before this is called.
pub async fn confirm_awaiting_operation(
    db: &SqlitePool,
    events: &EventBus,
    id: &str,
    actor_user_id: i64,
    token: &str,
) -> AppResult<OperationRow> {
    let Some(op) = get_operation(db, id).await? else {
        return Err(AppError::bad_request("unknown storage operation"));
    };
    if op.actor_user_id != actor_user_id {
        return Err(AppError::bad_request(
            "only the administrator who created the operation can confirm it",
        ));
    }
    if op.state != "awaiting_confirmation" {
        return Err(AppError::bad_request(format!(
            "operation is {}, not awaiting confirmation",
            op.state
        )));
    }
    if confirmation_expired(op.created_at, crate::db::now_ms()) {
        return Err(AppError::bad_request(
            "confirmation expired; create the operation again from a fresh preview",
        ));
    }
    let stored: Option<String> =
        sqlx::query_scalar("SELECT confirmation_hash FROM storage_operations WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await
            .map_err(|e| AppError::internal(format!("cannot load storage operation: {e}")))?
            .flatten();
    let Some(stored) = stored else {
        return Err(AppError::bad_request("operation has no confirmation token"));
    };
    if !ct_equal(&confirmation_hash(token), &stored) {
        return Err(AppError::bad_request("confirmation does not match"));
    }
    sqlx::query(
        "UPDATE storage_operations SET state = 'queued', confirmation_hash = NULL WHERE id = ?",
    )
    .bind(id)
    .execute(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot confirm storage operation: {e}")))?;
    set_state(db, events, id, "queued", None, None).await;
    let op = get_operation(db, id)
        .await?
        .ok_or_else(|| AppError::internal("confirmed storage operation vanished"))?;
    Ok(op)
}

/// Maximum failed confirmation attempts (wrong token or wrong step-up)
/// before the operation is failed outright, so a stolen session cannot
/// brute-force the TOTP step-up or the one-shot token.
pub const MAX_CONFIRM_ATTEMPTS: i64 = 5;

/// Record a failed confirmation attempt for an `awaiting_confirmation`
/// operation. Returns the new attempt count. At the limit the operation
/// is failed (`confirmation_locked`) and the caller reports that instead
/// of the underlying mismatch.
pub async fn record_confirm_attempt(
    db: &SqlitePool,
    events: &EventBus,
    id: &str,
) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "UPDATE storage_operations SET confirm_attempts = confirm_attempts + 1 WHERE id = ? \
         RETURNING confirm_attempts",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot record confirmation attempt: {e}")))?;
    if count >= MAX_CONFIRM_ATTEMPTS {
        set_state(
            db,
            events,
            id,
            "failed",
            Some("confirmation_locked"),
            Some("too many failed confirmation attempts"),
        )
        .await;
    }
    Ok(count)
}

/// Cancel an `awaiting_confirmation` operation. Nothing has run yet, so
/// this only closes the journal row.
pub async fn cancel_awaiting_operation(
    db: &SqlitePool,
    events: &EventBus,
    id: &str,
    actor_user_id: i64,
) -> AppResult<OperationRow> {
    let Some(op) = get_operation(db, id).await? else {
        return Err(AppError::bad_request("unknown storage operation"));
    };
    if op.actor_user_id != actor_user_id {
        return Err(AppError::bad_request(
            "only the administrator who created the operation can cancel it",
        ));
    }
    if op.state != "awaiting_confirmation" {
        return Err(AppError::bad_request(format!(
            "operation is {}, not awaiting confirmation",
            op.state
        )));
    }
    set_state(
        db,
        events,
        id,
        "cancelled",
        Some("cancelled"),
        Some("cancelled by the administrator"),
    )
    .await;
    let op = get_operation(db, id)
        .await?
        .ok_or_else(|| AppError::internal("cancelled storage operation vanished"))?;
    Ok(op)
}

/// Spawn the runner for a confirmed operation, by its `operation` name.
/// Unknown names are never spawned — a forged journal row cannot run
/// anything.
pub fn spawn_runner(state: AppState, op: &OperationRow) {
    match op.operation.as_str() {
        "mount" => tokio::spawn(run_mount_job(state, op.id.clone())),
        "unmount" => tokio::spawn(run_unmount_job(state, op.id.clone())),
        "format" => tokio::spawn(run_format_job(state, op.id.clone())),
        "partition-create" => tokio::spawn(run_partition_create_job(state, op.id.clone())),
        "partition-delete" => tokio::spawn(run_partition_delete_job(state, op.id.clone())),
        _ => tokio::spawn(async {}),
    };
}

/// Fail a destructive operation and audit the outcome in one call, so
/// the runner's preflight refusals stay uniform.
async fn fail_destructive(
    state: &AppState,
    op: &OperationRow,
    code: &str,
    message: &str,
    audit_detail: &str,
) {
    fail_operation(&state.db, &state.events, &op.id, code, message).await;
    audit_outcome(
        state,
        op.actor_user_id,
        &op.operation,
        &op.id,
        &op.target_identity,
        false,
        audit_detail,
    )
    .await;
}

/// The partition number of an inventory partition path, given its disk
/// (`/dev/sdb` + `/dev/sdb1` → 1, `/dev/nvme0n1` + `/dev/nvme0n1p2` → 2).
/// The `p` separator only exists when the disk name ends in a digit, so
/// `/dev/sdbp1` is not partition 1 of `/dev/sdb`.
fn partition_number_of(device_path: &str, partition_path: &str) -> Option<u32> {
    let rest = partition_path.strip_prefix(device_path)?;
    let rest = if device_path
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_digit())
    {
        rest.strip_prefix('p')?
    } else {
        rest
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

pub(crate) fn find_partition_by_number<'a>(
    inventory: &'a host_storage::InventoryDto,
    device_path: &str,
    number: u32,
) -> Option<(&'a host_storage::DeviceDto, &'a host_storage::PartitionDto)> {
    for device in &inventory.devices {
        if device.path != device_path {
            continue;
        }
        for partition in &device.partitions {
            if partition_number_of(device_path, &partition.path) == Some(number) {
                return Some((device, partition));
            }
        }
    }
    None
}

/// Is `device_path` the disk that holds the running system? True when any
/// of its partitions is mounted at `/`, `/boot` or `/boot/efi`, or covers
/// one of RAST's own directories. Formatting or partitioning that disk is
/// refused outright — the system disk is never a Tahap 4 target.
pub(crate) fn device_is_system_disk(
    inventory: &host_storage::InventoryDto,
    config: &crate::config::Config,
    device_path: &str,
) -> bool {
    let system_points = ["/", "/boot", "/boot/efi"];
    let rast_dirs = [
        config.data_dir.to_string_lossy().into_owned(),
        config.storage_dir.to_string_lossy().into_owned(),
    ];
    for device in &inventory.devices {
        if device.path != device_path {
            continue;
        }
        for partition in &device.partitions {
            let Some(mount_point) = partition.mount_point.as_deref() else {
                continue;
            };
            if system_points.contains(&mount_point) {
                return true;
            }
            if rast_dirs
                .iter()
                .any(|dir| dir == mount_point || dir.starts_with(&format!("{mount_point}/")))
            {
                return true;
            }
        }
    }
    false
}

/// Is this partition a managed mount (desired `mounted`) or the mount of a
/// registered Host Files root? Both refuse a destructive operation.
pub(crate) async fn partition_is_managed_or_root(
    db: &SqlitePool,
    partition: &host_storage::PartitionDto,
) -> bool {
    if let Some(uuid) = &partition.uuid {
        let managed: Option<String> = sqlx::query_scalar(
            "SELECT mount_point FROM managed_mounts WHERE desired_state = 'mounted' AND filesystem_uuid = ? LIMIT 1",
        )
        .bind(uuid)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();
        if managed.is_some() {
            return true;
        }
        let root: Option<String> =
            sqlx::query_scalar("SELECT id FROM host_roots WHERE filesystem_uuid = ? LIMIT 1")
                .bind(uuid)
                .fetch_optional(db)
                .await
                .ok()
                .flatten();
        if root.is_some() {
            return true;
        }
    }
    if let Some(mount_point) = &partition.mount_point {
        let root: Option<String> =
            sqlx::query_scalar("SELECT id FROM host_roots WHERE mount_point = ? LIMIT 1")
                .bind(mount_point)
                .fetch_optional(db)
                .await
                .ok()
                .flatten();
        if root.is_some() {
            return true;
        }
    }
    false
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

/// What adopting a CasaOS-owned mount recorded, as the API returns it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptedMount {
    pub mount_point: String,
    pub filesystem_uuid: String,
    pub filesystem: String,
    pub read_only: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetachedMount {
    pub mount_point: String,
    pub detached: bool,
}

/// Forget CasaOS mount adoption only. Never unmount, remove files, call the
/// helper/Docker, or alter CasaOS boot configuration. Only exact /DATA children
/// are eligible: ordinary RAST-managed mounts must not use this escape hatch.
/// A missing row is an idempotent success, including when the disk is offline.
pub(crate) async fn detach_casaos_mount(
    db: &SqlitePool,
    mount_point: &str,
) -> AppResult<DetachedMount> {
    let eligible = mount_point.strip_prefix("/DATA/").is_some_and(|suffix| {
        suffix
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
    });
    if !eligible {
        return Err(AppError::bad_request(
            "only adopted /DATA child mounts can be detached",
        ));
    }
    let _ownership = MOUNT_OWNERSHIP_LOCK.lock().await;
    // One atomic statement: no gap between checking the operation journal and
    // deleting ownership. Refuse any in-flight storage operation conservatively.
    let deleted: Option<String> = sqlx::query_scalar(
        "DELETE FROM managed_mounts WHERE mount_point = ? \
         AND NOT EXISTS (SELECT 1 FROM storage_operations \
             WHERE state NOT IN ('succeeded', 'failed', 'cancelled')) \
         RETURNING id",
    )
    .bind(mount_point)
    .fetch_optional(db)
    .await
    .map_err(|e| AppError::internal(format!("cannot detach mount adoption: {e}")))?;
    if deleted.is_none() {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM managed_mounts WHERE mount_point = ?)")
                .bind(mount_point)
                .fetch_one(db)
                .await
                .map_err(|e| AppError::internal(format!("cannot check mount adoption: {e}")))?;
        if exists {
            return Err(AppError::Conflict(
                "wait for active storage operations before detaching".into(),
            ));
        }
    }
    Ok(DetachedMount {
        mount_point: mount_point.to_string(),
        detached: deleted.is_some(),
    })
}

/// Adopt an observed CasaOS-owned mount as a RAST managed mount (Tahap 5
/// step 2, proposal §12 + §14.5). Performs no mount syscall: the mount is
/// already there, and adoption only records desired state `mounted`
/// through the same row a mount job writes, so startup reconciliation
/// keeps it and the coexistence report starts calling it RAST-owned.
///
/// Refusals (fail-closed):
/// * mount not observed in the mount table → 404;
/// * mount not CasaOS-owned (anything under `/DATA`) → 400;
/// * the `/DATA` mountpoint itself → 400: the core data dir is never
///   adopted or moved until backup + rollback are verified separately;
/// * pseudo filesystems → 400;
/// * filesystem UUID unknown → 400 (identity is mandatory for a managed
///   mount: a device path that changes after reboot must not silently
///   rebind the adoption to another disk).
pub(crate) async fn adopt_casaos_mount(
    db: &SqlitePool,
    config: &Config,
    mount_point: &str,
    actor_id: i64,
) -> AppResult<AdoptedMount> {
    use crate::host_storage::casaos;
    let _ownership = MOUNT_OWNERSHIP_LOCK.lock().await;
    let inventory = collect_inventory(config);
    let Some(mount) = inventory
        .mounts
        .iter()
        .find(|m| m.mount_point == mount_point)
    else {
        return Err(AppError::NotFound("mount not observed"));
    };
    if mount.pseudo {
        return Err(AppError::bad_request(
            "pseudo filesystems cannot be adopted",
        ));
    }
    if mount_point == casaos::DATA_DIR {
        return Err(AppError::bad_request(
            "/DATA itself is never adopted: the core data dir stays put until backup and rollback are verified",
        ));
    }
    // Eligibility uses default ownership, not the post-adoption report label:
    // retrying an adoption must still upsert the same managed mount safely.
    let owner = casaos::mount_owner(mount_point, &config.data_dir, &config.storage_dir, &[]);
    if owner != "casaos" {
        return Err(AppError::bad_request(format!(
            "mount is not CasaOS-owned (owner: {owner})"
        )));
    }
    let mut found: Option<(host_storage::DeviceDto, host_storage::PartitionDto)> = None;
    for device in &inventory.devices {
        for partition in &device.partitions {
            if same_source(&mount.source, std::path::Path::new(&partition.path)) {
                found = Some((device.clone(), partition.clone()));
                break;
            }
        }
        if found.is_some() {
            break;
        }
    }
    let Some((device, partition)) = found else {
        return Err(AppError::bad_request(
            "mount source is not a known partition",
        ));
    };
    let Some(uuid) = partition.uuid.clone() else {
        return Err(AppError::bad_request(
            "filesystem UUID is unknown: adoption needs a stable identity",
        ));
    };
    let options: Vec<&str> = mount
        .options
        .split(',')
        .filter(|o| policy::ALLOWED_MOUNT_OPTIONS.contains(o))
        .collect();
    let mount_options = json!({
        "readOnly": mount.readonly,
        "options": options,
    });
    upsert_managed_mount(
        db,
        ManagedMountRecord {
            filesystem_uuid: &uuid,
            partition_uuid: partition.part_uuid.as_deref(),
            device_wwn: device.wwn.as_deref(),
            last_device_path: &partition.path,
            mount_point,
            filesystem_type: &mount.filesystem,
            mount_options: &mount_options,
            created_by: actor_id,
        },
    )
    .await?;
    Ok(AdoptedMount {
        mount_point: mount_point.to_string(),
        filesystem_uuid: uuid,
        filesystem: mount.filesystem.clone(),
        read_only: mount.readonly,
    })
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
/// Run a format operation to its terminal state. Never panics; every
/// failure lands in the journal with a safe error. The helper does the
/// `mkfs` call; this runner only re-derives the target from the live
/// inventory, refuses system/managed/mounted targets, and verifies the
/// new filesystem afterwards.
pub async fn run_format_job(state: AppState, operation_id: String) {
    let db = &state.db;
    let events = &state.events;
    let Some(op) = get_operation(db, &operation_id).await.ok().flatten() else {
        return;
    };
    let request: FormatRequestBody = match serde_json::from_str(&op.request_summary) {
        Ok(request) => request,
        Err(_) => {
            fail_destructive(
                &state,
                &op,
                "helper_error",
                "stored format request is invalid",
                "invalid stored request",
            )
            .await;
            return;
        }
    };
    let target = request.target.target_identity();
    set_state(db, events, &operation_id, "preflight", None, None).await;

    let inventory = collect_inventory(&state.config);
    let Some((device, partition)) = find_partition_by_number(
        &inventory,
        &request.target.device_path,
        request.target.partition_number,
    ) else {
        fail_destructive(
            &state,
            &op,
            "identity_conflict",
            "no such partition in the live inventory",
            "preflight: partition not found",
        )
        .await;
        return;
    };
    if partition.size_bytes != request.target.size_bytes
        || request
            .target
            .part_uuid
            .as_ref()
            .is_some_and(|uuid| partition.part_uuid.as_deref() != Some(uuid.as_str()))
        || request
            .target
            .filesystem_uuid
            .as_ref()
            .is_some_and(|uuid| partition.uuid.as_deref() != Some(uuid.as_str()))
    {
        fail_destructive(
            &state,
            &op,
            "identity_conflict",
            "partition identity changed since the preview",
            "preflight: identity changed",
        )
        .await;
        return;
    }
    if partition.mount_point.is_some() {
        fail_destructive(
            &state,
            &op,
            "target_mounted",
            "partition is mounted; unmount it before formatting",
            "preflight: target mounted",
        )
        .await;
        return;
    }
    if device_is_system_disk(&inventory, &state.config, &device.path) {
        fail_destructive(
            &state,
            &op,
            "target_in_use",
            "disk holds the running system; it can never be formatted",
            "preflight: system disk",
        )
        .await;
        return;
    }
    if partition_is_managed_or_root(db, partition).await {
        fail_destructive(
            &state,
            &op,
            "target_in_use",
            "partition is a managed mount or a Host Files root",
            "preflight: target in use",
        )
        .await;
        return;
    }
    let client = StorageHelperClient::default();
    if !client.available().await {
        fail_destructive(
            &state,
            &op,
            "helper_unavailable",
            "storage helper is not running; start it with `sudo rast storage enable`",
            "preflight: helper unavailable",
        )
        .await;
        return;
    }

    set_state(db, events, &operation_id, "applying", None, None).await;
    let formatted = match client
        .format(
            &operation_id,
            request.target.identity(),
            &request.filesystem,
            request.label.clone(),
        )
        .await
    {
        Ok(formatted) => formatted,
        Err(crate::host_storage::client::HelperError::Failed { code, message }) => {
            fail_destructive(&state, &op, &code, &message, "helper refused the format").await;
            return;
        }
        Err(e) => {
            fail_destructive(&state, &op, "helper_error", &e.to_string(), "helper error").await;
            return;
        }
    };

    // Verify against a fresh inventory: the partition must now carry the
    // requested filesystem and the UUID the helper reported.
    set_state(db, events, &operation_id, "verified", None, None).await;
    let after = collect_inventory(&state.config);
    let verified = find_partition_by_number(
        &after,
        &request.target.device_path,
        request.target.partition_number,
    )
    .is_some_and(|(_, partition)| {
        partition.filesystem.as_deref() == Some(request.filesystem.as_str())
            && partition.uuid.as_deref() == Some(formatted.filesystem_uuid.as_str())
    });
    if !verified {
        fail_destructive(
            &state,
            &op,
            "format_failed",
            "format reported success but the new filesystem is not visible",
            "verify: new filesystem not visible",
        )
        .await;
        return;
    }
    set_state(db, events, &operation_id, "succeeded", Some("ok"), None).await;
    audit_outcome(
        &state,
        op.actor_user_id,
        "format",
        &operation_id,
        &target,
        true,
        &format!(
            "formatted to {} with new UUID {}",
            request.filesystem, formatted.filesystem_uuid
        ),
    )
    .await;
}

/// Run a partition-create operation to its terminal state.
pub async fn run_partition_create_job(state: AppState, operation_id: String) {
    let db = &state.db;
    let events = &state.events;
    let Some(op) = get_operation(db, &operation_id).await.ok().flatten() else {
        return;
    };
    let request: PartitionCreateRequestBody = match serde_json::from_str(&op.request_summary) {
        Ok(request) => request,
        Err(_) => {
            fail_destructive(
                &state,
                &op,
                "helper_error",
                "stored partition-create request is invalid",
                "invalid stored request",
            )
            .await;
            return;
        }
    };
    let target = format!("{} +{} bytes", request.device_path, request.size_bytes);
    set_state(db, events, &operation_id, "preflight", None, None).await;

    let inventory = collect_inventory(&state.config);
    let Some(device) = inventory
        .devices
        .iter()
        .find(|device| device.path == request.device_path)
    else {
        fail_destructive(
            &state,
            &op,
            "identity_conflict",
            "no such device in the live inventory",
            "preflight: device not found",
        )
        .await;
        return;
    };
    if device.size_bytes != request.device_size_bytes
        || request
            .device_serial
            .as_ref()
            .is_some_and(|serial| device.serial.as_deref() != Some(serial.as_str()))
    {
        fail_destructive(
            &state,
            &op,
            "identity_conflict",
            "disk identity changed since the preview",
            "preflight: identity changed",
        )
        .await;
        return;
    }
    if device.readonly {
        fail_destructive(
            &state,
            &op,
            "device_readonly",
            "disk is read-only",
            "preflight: device read-only",
        )
        .await;
        return;
    }
    if device_is_system_disk(&inventory, &state.config, &device.path) {
        fail_destructive(
            &state,
            &op,
            "target_in_use",
            "disk holds the running system; it can never be partitioned",
            "preflight: system disk",
        )
        .await;
        return;
    }
    let client = StorageHelperClient::default();
    if !client.available().await {
        fail_destructive(
            &state,
            &op,
            "helper_unavailable",
            "storage helper is not running; start it with `sudo rast storage enable`",
            "preflight: helper unavailable",
        )
        .await;
        return;
    }

    set_state(db, events, &operation_id, "applying", None, None).await;
    let created = match client
        .partition_create(&operation_id, request.identity(), request.size_bytes)
        .await
    {
        Ok(created) => created,
        Err(crate::host_storage::client::HelperError::Failed { code, message }) => {
            fail_destructive(&state, &op, &code, &message, "helper refused the create").await;
            return;
        }
        Err(e) => {
            fail_destructive(&state, &op, "helper_error", &e.to_string(), "helper error").await;
            return;
        }
    };

    set_state(db, events, &operation_id, "verified", None, None).await;
    let after = collect_inventory(&state.config);
    let verified = find_partition_by_number(&after, &request.device_path, created.partition_number)
        .is_some_and(|(_, partition)| partition.size_bytes == created.size_bytes);
    if !verified {
        fail_destructive(
            &state,
            &op,
            "partition_failed",
            "partition was created but is not visible in the inventory",
            "verify: new partition not visible",
        )
        .await;
        return;
    }
    set_state(db, events, &operation_id, "succeeded", Some("ok"), None).await;
    audit_outcome(
        &state,
        op.actor_user_id,
        "partition-create",
        &operation_id,
        &target,
        true,
        &format!(
            "created partition {} ({} bytes)",
            created.partition_number, created.size_bytes
        ),
    )
    .await;
}

/// Run a partition-delete operation to its terminal state.
pub async fn run_partition_delete_job(state: AppState, operation_id: String) {
    let db = &state.db;
    let events = &state.events;
    let Some(op) = get_operation(db, &operation_id).await.ok().flatten() else {
        return;
    };
    let request: PartitionDeleteRequestBody = match serde_json::from_str(&op.request_summary) {
        Ok(request) => request,
        Err(_) => {
            fail_destructive(
                &state,
                &op,
                "helper_error",
                "stored partition-delete request is invalid",
                "invalid stored request",
            )
            .await;
            return;
        }
    };
    let target = request.target.target_identity();
    set_state(db, events, &operation_id, "preflight", None, None).await;

    let inventory = collect_inventory(&state.config);
    let Some((device, partition)) = find_partition_by_number(
        &inventory,
        &request.target.device_path,
        request.target.partition_number,
    ) else {
        fail_destructive(
            &state,
            &op,
            "identity_conflict",
            "no such partition in the live inventory",
            "preflight: partition not found",
        )
        .await;
        return;
    };
    if partition.size_bytes != request.target.size_bytes
        || request
            .target
            .part_uuid
            .as_ref()
            .is_some_and(|uuid| partition.part_uuid.as_deref() != Some(uuid.as_str()))
        || request
            .target
            .filesystem_uuid
            .as_ref()
            .is_some_and(|uuid| partition.uuid.as_deref() != Some(uuid.as_str()))
    {
        fail_destructive(
            &state,
            &op,
            "identity_conflict",
            "partition identity changed since the preview",
            "preflight: identity changed",
        )
        .await;
        return;
    }
    if partition.mount_point.is_some() {
        fail_destructive(
            &state,
            &op,
            "target_mounted",
            "partition is mounted; unmount it before deleting",
            "preflight: target mounted",
        )
        .await;
        return;
    }
    if device_is_system_disk(&inventory, &state.config, &device.path) {
        fail_destructive(
            &state,
            &op,
            "target_in_use",
            "disk holds the running system; its partitions can never be deleted",
            "preflight: system disk",
        )
        .await;
        return;
    }
    if partition_is_managed_or_root(db, partition).await {
        fail_destructive(
            &state,
            &op,
            "target_in_use",
            "partition is a managed mount or a Host Files root",
            "preflight: target in use",
        )
        .await;
        return;
    }
    let client = StorageHelperClient::default();
    if !client.available().await {
        fail_destructive(
            &state,
            &op,
            "helper_unavailable",
            "storage helper is not running; start it with `sudo rast storage enable`",
            "preflight: helper unavailable",
        )
        .await;
        return;
    }

    set_state(db, events, &operation_id, "applying", None, None).await;
    if let Err(e) = client
        .partition_delete(&operation_id, request.target.identity())
        .await
    {
        match e {
            crate::host_storage::client::HelperError::Failed { code, message } => {
                fail_destructive(&state, &op, &code, &message, "helper refused the delete").await;
            }
            _ => {
                fail_destructive(&state, &op, "helper_error", &e.to_string(), "helper error").await;
            }
        }
        return;
    }

    // Verify against a fresh inventory: the partition must be gone. Any
    // stale managed-mount or Host Files row for it is removed — preflight
    // already refused the live ones, so these can only be leftovers.
    set_state(db, events, &operation_id, "verified", None, None).await;
    let after = collect_inventory(&state.config);
    if find_partition_by_number(
        &after,
        &request.target.device_path,
        request.target.partition_number,
    )
    .is_some()
    {
        fail_destructive(
            &state,
            &op,
            "partition_failed",
            "partition delete reported success but the partition is still there",
            "verify: partition still present",
        )
        .await;
        return;
    }
    let _ = sqlx::query(
        "DELETE FROM managed_mounts WHERE last_device_path = ? OR (filesystem_uuid IS NOT NULL AND filesystem_uuid = ?)",
    )
    .bind(&partition.path)
    .bind(partition.uuid.as_deref().unwrap_or(""))
    .execute(db)
    .await;
    let _ = sqlx::query("DELETE FROM host_roots WHERE filesystem_uuid = ? OR mount_point = ?")
        .bind(partition.uuid.as_deref().unwrap_or(""))
        .bind(partition.mount_point.as_deref().unwrap_or(""))
        .execute(db)
        .await;
    set_state(db, events, &operation_id, "succeeded", Some("ok"), None).await;
    audit_outcome(
        &state,
        op.actor_user_id,
        "partition-delete",
        &operation_id,
        &target,
        true,
        "deleted the partition",
    )
    .await;
}

pub async fn reconcile_on_startup(state: AppState) {
    let _ownership = MOUNT_OWNERSHIP_LOCK.lock().await;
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
    fn confirmation_token_is_one_shot_and_time_boxed() {
        let token = new_confirmation_token();
        assert_eq!(token.len(), 64);
        assert_ne!(new_confirmation_token(), token);
        let hash = confirmation_hash(&token);
        assert_eq!(hash, confirmation_hash(&token));
        assert_ne!(hash, confirmation_hash("other"));
        assert!(ct_equal(&hash, &hash));
        assert!(!ct_equal(&hash, "0"));
        assert!(!confirmation_expired(1_000_000, 1_000_000 + 899_000));
        assert!(confirmation_expired(1_000_000, 1_000_000 + 901_000));
    }

    #[test]
    fn partition_number_parses_kernel_naming() {
        assert_eq!(partition_number_of("/dev/sdb", "/dev/sdb1"), Some(1));
        assert_eq!(partition_number_of("/dev/sdb", "/dev/sdb12"), Some(12));
        assert_eq!(
            partition_number_of("/dev/nvme0n1", "/dev/nvme0n1p2"),
            Some(2)
        );
        assert_eq!(
            partition_number_of("/dev/mmcblk0", "/dev/mmcblk0p1"),
            Some(1)
        );
        assert_eq!(partition_number_of("/dev/sdb", "/dev/sdb"), None);
        assert_eq!(partition_number_of("/dev/sdb", "/dev/sdc1"), None);
        assert_eq!(partition_number_of("/dev/sdb", "/dev/sdbp1"), None);
    }

    #[test]
    fn mount_request_defaults_to_read_only() {
        let body: MountRequestBody =
            serde_json::from_str(r#"{"filesystemUuid":"u","mountPoint":"/mnt/a"}"#).unwrap();
        assert!(body.read_only);
        assert!(body.options.is_empty());
    }
}
