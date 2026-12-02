//! Host storage (admin-only): read-only inventory of block devices and mounts,
//! admin-approved host roots, and a hardened host-file resolver.
//!
//! Implements Tahap 0 (read-only inventory), Tahap 1 (read-only Host Files),
//! the Tahap 2 write path on admin-approved data roots, and Tahap 3
//! (mount/unmount of existing filesystems via the privileged helper in
//! [`daemon`], journalled in `storage_operations` and driven by [`jobs`]).
//! Tahap 4 (partition/format/pool) is NOT implemented here. See
//! `docs/HOST_STORAGE.md`.
//!
//! Security model (mirrors `src/storage`):
//! * every handler extracts `AdminUser`; the desktop hiding the apps is not
//!   the access control;
//! * the RAST HTTP server stays unprivileged (`User=rast`); this module only
//!   *reads* the host (mount table, sysfs, `/dev/disk`) and the files under
//!   roots an administrator explicitly approved;
//! * client paths are logical, relative components only: `..`, absolute
//!   filesystem paths, NUL/control characters and backslashes are rejected,
//!   and any symlink component is refused outright (no `openat2` dependency:
//!   refusing symlinks removes the traversal/TOCTOU path entirely);
//! * a registered root records the mount point + filesystem UUID it was
//!   approved on; if that mount is gone or the identity changed, the root
//!   resolves as degraded and every operation fails closed instead of
//!   writing into the underlying directory.
//!
//! OWNER: teammate `backend-storage`.

pub mod casaos;
pub mod client;
pub mod daemon;
pub mod jobs;
pub mod policy;
pub mod protocol;
pub mod unit;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::Serialize;
use sqlx::{Row, SqlitePool};
use sysinfo::Disks;

use crate::{
    config::Config,
    error::{AppError, AppResult},
    storage::safe_path,
};

// ---------------------------------------------------------------------------
// Inventory DTOs
// ---------------------------------------------------------------------------

/// One partition / filesystem on a block device.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionDto {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub filesystem: Option<String>,
    pub uuid: Option<String>,
    pub part_uuid: Option<String>,
    pub mount_point: Option<String>,
}

/// One physical block device (disk, USB stick, ...).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceDto {
    pub name: String,
    pub path: String,
    pub model: Option<String>,
    pub vendor: Option<String>,
    pub size_bytes: u64,
    pub removable: bool,
    pub readonly: bool,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub partitions: Vec<PartitionDto>,
}

/// One mounted filesystem, from the kernel mount table.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MountDto {
    pub source: String,
    pub mount_point: String,
    pub filesystem: String,
    pub options: String,
    pub readonly: bool,
    /// Kernel pseudo-filesystem (`proc`, `sysfs`, ...) or container internal
    /// (`overlayfs`): telemetry only, never a storage volume.
    pub pseudo: bool,
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

/// RAST's own volumes, for context next to the host mounts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RastVolumesDto {
    pub data_dir: String,
    pub storage_dir: String,
    pub data_total_bytes: Option<u64>,
    pub data_available_bytes: Option<u64>,
    pub storage_total_bytes: Option<u64>,
    pub storage_available_bytes: Option<u64>,
}

/// Whole read-only inventory snapshot.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryDto {
    pub devices: Vec<DeviceDto>,
    pub mounts: Vec<MountDto>,
    pub rast: RastVolumesDto,
    pub collected_at_ms: i64,
}

/// One row of `/proc/self/mountinfo` (internal; [`MountDto`] is the API shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub mount_point: String,
    pub fs_type: String,
    pub source: String,
    pub options: String,
}

/// Filesystems that are kernel/container internals, not storage volumes.
fn is_pseudo_fs(fs: &str) -> bool {
    matches!(
        fs,
        "proc"
            | "sysfs"
            | "devpts"
            | "devtmpfs"
            | "cgroup"
            | "cgroup2"
            | "securityfs"
            | "debugfs"
            | "tracefs"
            | "fusectl"
            | "configfs"
            | "mqueue"
            | "pstore"
            | "autofs"
            | "binfmt_misc"
            | "rpc_pipefs"
            | "nfsd"
            | "bpf"
            | "hugetlbfs"
            | "efivarfs"
            | "selinuxfs"
            | "overlay"
            | "overlayfs"
            | "nsfs"
    )
}

/// Unescape the octal escapes `/proc/self/mountinfo` uses (`\040` space,
/// `\011` tab, `\012` newline, `\134` backslash).
pub fn unescape_mount_field(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
        {
            let code =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(code);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse one `/proc/self/mountinfo` line.
///
/// Layout: `<id> <parent> <major:minor> <root> <mountpoint> <options> ... - <fstype> <source> ...`
/// Mount points never contain a literal space (they are octal-escaped), so
/// splitting on spaces is safe once the ` - ` separator is found.
pub fn parse_mountinfo_line(line: &str) -> Option<MountEntry> {
    let (left, right) = line.split_once(" - ")?;
    let fields: Vec<&str> = left.split(' ').collect();
    if fields.len() < 6 {
        return None;
    }
    let right_fields: Vec<&str> = right.split(' ').collect();
    if right_fields.len() < 2 {
        return None;
    }
    Some(MountEntry {
        mount_point: unescape_mount_field(fields[4]),
        fs_type: right_fields[0].to_string(),
        source: unescape_mount_field(right_fields[1]),
        options: fields[5].to_string(),
    })
}

/// Read the current kernel mount table. An unreadable table yields no mounts
/// (best-effort telemetry); it never fails the inventory request.
pub fn read_mount_entries() -> Vec<MountEntry> {
    let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    text.lines().filter_map(parse_mountinfo_line).collect()
}

/// The mount whose mount point is the longest prefix of `path`
/// (`/` covers everything).
pub fn covering_mount<'a>(mounts: &'a [MountEntry], path: &Path) -> Option<&'a MountEntry> {
    let path_str = path.display().to_string();
    mounts
        .iter()
        .filter(|m| {
            path_str == m.mount_point
                || (m.mount_point == "/" && path_str.starts_with('/'))
                || path_str.starts_with(&format!("{}/", m.mount_point))
        })
        .max_by_key(|m| m.mount_point.len())
}

fn read_sysfs_string(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_sysfs_u64(path: &Path) -> Option<u64> {
    read_sysfs_string(path)?.parse().ok()
}

/// Map a `/dev/disk/by-*` directory: target device name -> link name
/// (e.g. `sda1` -> `8f3a...` for `by-uuid`, `wwn-0x5000...` for `by-id`).
fn disk_id_map(dir: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let Ok(target) = std::fs::read_link(entry.path()) else {
            continue;
        };
        if let Some(name) = target.file_name().and_then(|n| n.to_str()) {
            map.insert(
                name.to_string(),
                entry.file_name().to_string_lossy().into_owned(),
            );
        }
    }
    map
}

/// Capacity per mount point, from `sysinfo` (same source as the monitor).
fn capacity_by_mount() -> HashMap<String, (u64, u64)> {
    let Ok(disks) = Disks::new_with_refreshed_list() else {
        return HashMap::new();
    };
    disks
        .iter()
        .map(|d| {
            (
                d.mount_point().display().to_string(),
                (d.total_space(), d.available_space()),
            )
        })
        .collect()
}

/// Capacity of the deepest mount covering `path`, if any.
fn capacity_for_path(
    capacities: &HashMap<String, (u64, u64)>,
    path: &Path,
) -> (Option<u64>, Option<u64>) {
    let path_str = path.display().to_string();
    let mut best: Option<(&String, &(u64, u64))> = None;
    for (mount_point, cap) in capacities {
        let covers = path_str == *mount_point
            || (mount_point == "/" && path_str.starts_with('/'))
            || path_str.starts_with(&format!("{mount_point}/"));
        if covers
            && best
                .as_ref()
                .is_none_or(|(best_mp, _)| mount_point.len() > best_mp.len())
        {
            best = Some((mount_point, cap));
        }
    }
    best.map(|(_, c)| (Some(c.0), Some(c.1)))
        .unwrap_or((None, None))
}

fn collect_devices(
    uuids: &HashMap<String, String>,
    part_uuids: &HashMap<String, String>,
    by_id: &HashMap<String, String>,
    mounts: &[MountEntry],
) -> Vec<DeviceDto> {
    let mut devices = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/block") else {
        return devices;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
            continue;
        }
        let dev_dir = entry.path();
        let sectors = read_sysfs_u64(&dev_dir.join("size")).unwrap_or(0);
        let block_size = read_sysfs_u64(&dev_dir.join("queue/logical_block_size")).unwrap_or(512);
        let size_bytes = sectors.saturating_mul(block_size);
        let wwn = by_id
            .iter()
            .find(|(target, id)| target.as_str() == name && id.starts_with("wwn-"))
            .map(|(_, id)| id.trim_start_matches("wwn-").to_string());
        let mut partitions = Vec::new();
        if let Ok(children) = std::fs::read_dir(&dev_dir) {
            for child in children.flatten() {
                let child_name = child.file_name().to_string_lossy().into_owned();
                if !child_name.starts_with(&name)
                    || child_name == name
                    || !child.path().join("partition").exists()
                {
                    continue;
                }
                let p_sectors = read_sysfs_u64(&child.path().join("size")).unwrap_or(0);
                let dev_path = format!("/dev/{child_name}");
                let mounted = mounts.iter().find(|m| m.source == dev_path);
                partitions.push(PartitionDto {
                    name: child_name.clone(),
                    path: dev_path,
                    size_bytes: p_sectors.saturating_mul(block_size),
                    filesystem: mounted.map(|m| m.fs_type.clone()),
                    uuid: uuids.get(&child_name).cloned(),
                    part_uuid: part_uuids.get(&child_name).cloned(),
                    mount_point: mounted.map(|m| m.mount_point.clone()),
                });
            }
        }
        partitions.sort_by(|a, b| a.name.cmp(&b.name));
        devices.push(DeviceDto {
            name: name.clone(),
            path: format!("/dev/{name}"),
            model: read_sysfs_string(&dev_dir.join("device/model")),
            vendor: read_sysfs_string(&dev_dir.join("device/vendor")),
            size_bytes,
            removable: read_sysfs_u64(&dev_dir.join("removable")).unwrap_or(0) == 1,
            readonly: read_sysfs_u64(&dev_dir.join("ro")).unwrap_or(0) == 1,
            serial: read_sysfs_string(&dev_dir.join("device/serial")),
            wwn,
            partitions,
        });
    }
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    devices
}

/// Collect the whole read-only inventory snapshot.
pub fn collect_inventory(cfg: &Config) -> InventoryDto {
    let mounts_raw = read_mount_entries();
    let capacities = capacity_by_mount();
    let mounts: Vec<MountDto> = mounts_raw
        .iter()
        .map(|m| {
            let cap = capacities.get(&m.mount_point);
            MountDto {
                readonly: m.options.split(',').any(|o| o == "ro"),
                pseudo: is_pseudo_fs(&m.fs_type),
                total_bytes: cap.map(|c| c.0),
                available_bytes: cap.map(|c| c.1),
                source: m.source.clone(),
                mount_point: m.mount_point.clone(),
                filesystem: m.fs_type.clone(),
                options: m.options.clone(),
            }
        })
        .collect();
    let uuids = disk_id_map("/dev/disk/by-uuid");
    let part_uuids = disk_id_map("/dev/disk/by-partuuid");
    let by_id = disk_id_map("/dev/disk/by-id");
    let devices = collect_devices(&uuids, &part_uuids, &by_id, &mounts_raw);
    let (data_total, data_avail) = capacity_for_path(&capacities, &cfg.data_dir);
    let (storage_total, storage_avail) = capacity_for_path(&capacities, &cfg.storage_dir);
    InventoryDto {
        devices,
        mounts,
        rast: RastVolumesDto {
            data_dir: cfg.data_dir.display().to_string(),
            storage_dir: cfg.storage_dir.display().to_string(),
            data_total_bytes: data_total,
            data_available_bytes: data_avail,
            storage_total_bytes: storage_total,
            storage_available_bytes: storage_avail,
        },
        collected_at_ms: crate::db::now_ms(),
    }
}

// ---------------------------------------------------------------------------
// Host roots
// ---------------------------------------------------------------------------

/// One Host Files root: a built-in read-only root, or a root an administrator
/// explicitly approved (and stored in `host_roots`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRootDto {
    pub id: String,
    pub label: String,
    /// `builtin` (`host` / `rast`) or `registered`.
    pub kind: String,
    pub path: String,
    /// `read-only` or `read-write`.
    pub mode: String,
    /// `ok`, or `degraded` when the device/mount the root was approved on is
    /// gone or its identity changed. Degraded roots refuse every operation.
    pub status: String,
    pub mount_point: Option<String>,
    pub filesystem_uuid: Option<String>,
}

/// A root that passed the mount-identity check and is safe to operate on.
#[derive(Debug, Clone)]
pub struct ResolvedHostRoot {
    pub id: String,
    pub label: String,
    pub base: PathBuf,
    pub mode: String,
}

impl ResolvedHostRoot {
    pub fn readonly(&self) -> bool {
        self.mode == "read-only"
    }
}

#[derive(Debug, Clone)]
struct RegisteredRootRow {
    id: String,
    label: String,
    path: String,
    mode: String,
    mount_point: Option<String>,
    filesystem_uuid: Option<String>,
}

async fn list_registered_roots(pool: &SqlitePool) -> AppResult<Vec<RegisteredRootRow>> {
    let rows = sqlx::query(
        "SELECT id, label, path, mode, mount_point, filesystem_uuid \
         FROM host_roots ORDER BY label",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot list host roots: {e}")))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(RegisteredRootRow {
            id: row.get("id"),
            label: row.get("label"),
            path: row.get("path"),
            mode: row.get("mode"),
            mount_point: row.get("mount_point"),
            filesystem_uuid: row.get("filesystem_uuid"),
        });
    }
    Ok(out)
}

/// Mount-identity check for a registered root: the directory must still
/// exist, and the mount covering it must still be the one recorded at
/// approval time (same mount point, same filesystem UUID when known).
/// Anything else is `degraded`: fail closed, never write into the
/// underlying directory of a missing disk.
fn registered_root_status(
    row: &RegisteredRootRow,
    mounts: &[MountEntry],
    uuids: &HashMap<String, String>,
) -> String {
    let path = Path::new(&row.path);
    if !path.is_dir() {
        return "degraded".into();
    }
    let Some(covering) = covering_mount(mounts, path) else {
        return "degraded".into();
    };
    if row
        .mount_point
        .as_ref()
        .is_some_and(|expected| expected != &covering.mount_point)
    {
        return "degraded".into();
    }
    if let Some(expected_uuid) = &row.filesystem_uuid {
        let dev_name = covering
            .source
            .strip_prefix("/dev/")
            .unwrap_or(covering.source.as_str());
        if uuids.get(dev_name).is_none_or(|u| u != expected_uuid) {
            return "degraded".into();
        }
    }
    "ok".into()
}

/// All roots: the two built-ins plus every registered root with its live
/// status.
pub async fn list_roots(pool: &SqlitePool, cfg: &Config) -> AppResult<Vec<HostRootDto>> {
    let mounts = read_mount_entries();
    let uuids = disk_id_map("/dev/disk/by-uuid");
    let mut roots = vec![
        HostRootDto {
            id: "host".into(),
            label: "Root".into(),
            kind: "builtin".into(),
            path: "/".into(),
            mode: "read-only".into(),
            status: "ok".into(),
            mount_point: Some("/".into()),
            filesystem_uuid: None,
        },
        HostRootDto {
            id: "rast".into(),
            label: "RAST storage".into(),
            kind: "builtin".into(),
            path: cfg.storage_dir.display().to_string(),
            mode: "read-only".into(),
            status: if cfg.storage_dir.is_dir() {
                "ok".into()
            } else {
                "degraded".into()
            },
            mount_point: covering_mount(&mounts, &cfg.storage_dir).map(|m| m.mount_point.clone()),
            filesystem_uuid: None,
        },
    ];
    for row in list_registered_roots(pool).await? {
        let status = registered_root_status(&row, &mounts, &uuids);
        roots.push(HostRootDto {
            id: row.id,
            label: row.label,
            kind: "registered".into(),
            path: row.path,
            mode: row.mode,
            status,
            mount_point: row.mount_point,
            filesystem_uuid: row.filesystem_uuid,
        });
    }
    Ok(roots)
}

/// Resolve a root id to an operable root. Built-ins resolve directly;
/// registered roots must pass the mount-identity check first.
pub async fn resolve_root(
    pool: &SqlitePool,
    cfg: &Config,
    root_id: &str,
) -> AppResult<ResolvedHostRoot> {
    match root_id {
        "host" => Ok(ResolvedHostRoot {
            id: "host".into(),
            label: "Root".into(),
            base: PathBuf::from("/"),
            mode: "read-only".into(),
        }),
        "rast" => {
            let base = std::fs::canonicalize(&cfg.storage_dir)
                .map_err(|_| AppError::unavailable("RAST storage is unavailable"))?;
            Ok(ResolvedHostRoot {
                id: "rast".into(),
                label: "RAST storage".into(),
                base,
                mode: "read-only".into(),
            })
        }
        _ => {
            let row = sqlx::query(
                "SELECT id, label, path, mode, mount_point, filesystem_uuid \
                 FROM host_roots WHERE id = ?",
            )
            .bind(root_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot load host root: {e}")))?
            .map(|row| RegisteredRootRow {
                id: row.get("id"),
                label: row.get("label"),
                path: row.get("path"),
                mode: row.get("mode"),
                mount_point: row.get("mount_point"),
                filesystem_uuid: row.get("filesystem_uuid"),
            })
            .ok_or(AppError::NotFound("host root not found"))?;
            let mounts = read_mount_entries();
            let uuids = disk_id_map("/dev/disk/by-uuid");
            if registered_root_status(&row, &mounts, &uuids) != "ok" {
                return Err(AppError::unavailable(
                    "host root is unavailable: its device is missing or its mount changed",
                ));
            }
            let base = std::fs::canonicalize(&row.path)
                .map_err(|_| AppError::unavailable("host root is unavailable"))?;
            Ok(ResolvedHostRoot {
                id: row.id,
                label: row.label,
                base,
                mode: row.mode,
            })
        }
    }
}

/// Register a new host root. The caller already validated the path; the
/// covering mount + filesystem UUID at approval time are recorded so later
/// resolutions can fail closed when the device changes.
pub async fn insert_registered_root(
    pool: &SqlitePool,
    label: &str,
    canonical_path: &Path,
    mode: &str,
    created_by: i64,
) -> AppResult<String> {
    let mounts = read_mount_entries();
    let uuids = disk_id_map("/dev/disk/by-uuid");
    let covering = covering_mount(&mounts, canonical_path);
    let mount_point = covering.map(|m| m.mount_point.clone());
    let filesystem_uuid = covering.and_then(|m| {
        m.source
            .strip_prefix("/dev/")
            .and_then(|dev| uuids.get(dev).cloned())
    });
    let id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::now_ms();
    sqlx::query(
        "INSERT INTO host_roots \
         (id, label, path, mode, mount_point, filesystem_uuid, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(label)
    .bind(canonical_path.display().to_string())
    .bind(mode)
    .bind(&mount_point)
    .bind(&filesystem_uuid)
    .bind(created_by)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE constraint") {
            AppError::conflict("a host root with this path is already registered")
        } else {
            AppError::internal(format!("cannot register host root: {e}"))
        }
    })?;
    Ok(id)
}

/// Unregister a host root (removes the registration, never the data).
/// Returns false when the id does not exist.
pub async fn delete_registered_root(pool: &SqlitePool, id: &str) -> AppResult<bool> {
    let done = sqlx::query("DELETE FROM host_roots WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot unregister host root: {e}")))?;
    Ok(done.rows_affected() > 0)
}

/// Pseudo-filesystems and other places a host root must never point at.
pub fn forbidden_host_path(canonical: &Path) -> bool {
    const FORBIDDEN: &[&str] = &["/proc", "/sys", "/dev", "/run"];
    FORBIDDEN
        .iter()
        .any(|p| canonical == Path::new(p) || canonical.starts_with(format!("{p}/")))
}

/// Whether `canonical` may be a read-write root: never the host root itself,
/// never system directories, and never RAST's own data/storage directories
/// (those stay managed by File Station, not Host Files).
pub fn host_path_write_allowed(canonical: &Path, data_dir: &Path, storage_dir: &Path) -> bool {
    const SYSTEM: &[&str] = &[
        "/etc", "/usr", "/boot", "/var", "/bin", "/sbin", "/lib", "/lib64", "/opt",
    ];
    if canonical == Path::new("/") {
        return false;
    }
    if SYSTEM
        .iter()
        .any(|p| canonical == Path::new(p) || canonical.starts_with(format!("{p}/")))
    {
        return false;
    }
    if canonical.starts_with(data_dir) || canonical.starts_with(storage_dir) {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Host-file resolver + listings
// ---------------------------------------------------------------------------

/// Resolve a client-supplied logical path (`/`, `/a/b`) under a host root.
///
/// Every component is validated like File Station's (`..`, backslashes,
/// NUL/control characters rejected) and every component on disk is checked
/// with `symlink_metadata`: any symlink is refused outright, so no path can
/// escape the root through a planted link, and there is no
/// canonicalize-then-operate TOCTOU window.
pub fn resolve_host_path(base: &Path, rel: &str) -> AppResult<PathBuf> {
    let canonical_base = std::fs::canonicalize(base)
        .map_err(|_| AppError::unavailable("host root is unavailable"))?;
    let rel = rel.trim();
    if rel.is_empty() || !rel.starts_with('/') {
        return Err(AppError::bad_request("path must be absolute"));
    }
    let mut current = canonical_base.clone();
    for component in rel.split('/').filter(|s| !s.is_empty()) {
        safe_path::validate_component(component)?;
        current.push(component);
        let md = std::fs::symlink_metadata(&current)
            .map_err(|_| AppError::NotFound("path not found"))?;
        if md.file_type().is_symlink() {
            return Err(AppError::bad_request(
                "symlinks are not followed in host paths",
            ));
        }
    }
    let resolved =
        std::fs::canonicalize(&current).map_err(|_| AppError::NotFound("path not found"))?;
    if !resolved.starts_with(&canonical_base) {
        return Err(AppError::bad_request("path escapes the host root"));
    }
    Ok(resolved)
}

/// Open a resolved host file for download the way upstream's `files-bytes`
/// fix does (`e916d19`): lstat the checked name, open it with `O_NOFOLLOW`,
/// and confirm the descriptor is the same inode. A name swapped for a
/// symlink — or for a different file — between the check and the open is
/// refused instead of followed. Returns the open file and the checked
/// size; callers stream from the descriptor, capped at the checked size,
/// so the body can never exceed the declared `Content-Length`.
///
/// Residual, as in upstream: a swapped *parent* directory is not covered
/// here — [`resolve_host_path`] guards the components at resolve time.
pub async fn open_checked_file(path: &Path) -> AppResult<(tokio::fs::File, u64)> {
    let checked = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|_| AppError::NotFound("path not found"))?;
    if !checked.is_file() {
        return Err(AppError::bad_request(
            "only regular files can be downloaded",
        ));
    }
    let file = safe_path::open_read_no_follow_async(path).await?;
    safe_path::verify_same_inode(&file.metadata().await?, &checked)?;
    Ok((file, checked.len()))
}

/// One entry of a host directory listing.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostEntryDto {
    pub name: String,
    /// Logical path (`/a/b`), relative to the root.
    pub path: String,
    /// `dir`, `file`, `symlink` or `other`.
    pub kind: String,
    pub size_bytes: Option<u64>,
    pub modified_ms: Option<i64>,
    /// Symlink target, for `kind == "symlink"` (shown, never followed).
    pub target: Option<String>,
}

/// Directories scanned per listing at most; beyond that the listing reports
/// `truncated` instead of pinning a thread.
pub const MAX_HOST_SCAN_ENTRIES: usize = 10_000;

/// List one host directory, directories first, paginated.
/// Returns `(entries, total, truncated)`.
pub fn list_host_entries(
    base: &Path,
    rel: &str,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<HostEntryDto>, i64, bool)> {
    let dir = resolve_host_path(base, rel)?;
    if !dir.is_dir() {
        return Err(AppError::bad_request("path is not a directory"));
    }
    let read = std::fs::read_dir(&dir)
        .map_err(|e| AppError::internal(format!("cannot list directory: {e}")))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in read {
        let Ok(entry) = entry else { continue };
        if entries.len() >= MAX_HOST_SCAN_ENTRIES {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let (kind, target) = if ft.is_dir() {
            ("dir", None)
        } else if ft.is_symlink() {
            (
                "symlink",
                std::fs::read_link(entry.path())
                    .ok()
                    .map(|p| p.display().to_string()),
            )
        } else if ft.is_file() {
            ("file", None)
        } else {
            ("other", None)
        };
        let meta = entry.metadata().ok();
        let size_bytes = if kind == "file" {
            meta.as_ref().map(|m| m.len())
        } else {
            None
        };
        let modified_ms = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        let path = if rel == "/" {
            format!("/{name}")
        } else {
            format!("{rel}/{name}")
        };
        entries.push(HostEntryDto {
            name,
            path,
            kind: kind.into(),
            size_bytes,
            modified_ms,
            target,
        });
    }
    entries.sort_by(|a, b| {
        (b.kind == "dir")
            .cmp(&(a.kind == "dir"))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let total = entries.len() as i64;
    let start = ((page - 1).max(0) * per_page).max(0) as usize;
    let page_entries = if start < entries.len() {
        let end = (start + per_page as usize).min(entries.len());
        entries[start..end].to_vec()
    } else {
        Vec::new()
    };
    Ok((page_entries, total, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn unescape_mount_field_handles_octal_escapes() {
        assert_eq!(unescape_mount_field("/mnt/my\\040disk"), "/mnt/my disk");
        assert_eq!(unescape_mount_field("plain"), "plain");
        // A backslash is escaped as \134 by the kernel, not as \\.
        assert_eq!(unescape_mount_field("a\\134b"), "a\\b");
        // Anything else passes through unchanged.
        assert_eq!(unescape_mount_field("a\\\\b"), "a\\\\b");
    }

    #[test]
    fn parse_mountinfo_line_reads_fields() {
        let line = "36 26 0:32 / /sys rw,nosuid,nodev,noexec,relatime shared:7 - sysfs sysfs rw";
        let entry = parse_mountinfo_line(line).expect("parses");
        assert_eq!(entry.mount_point, "/sys");
        assert_eq!(entry.fs_type, "sysfs");
        assert_eq!(entry.source, "sysfs");
        assert_eq!(entry.options, "rw,nosuid,nodev,noexec,relatime");
    }

    #[test]
    fn parse_mountinfo_line_unescapes_spaces() {
        let line = "40 26 8:1 / /mnt/my\\040disk rw,relatime shared:9 - ext4 /dev/sdb1 rw";
        let entry = parse_mountinfo_line(line).expect("parses");
        assert_eq!(entry.mount_point, "/mnt/my disk");
        assert_eq!(entry.fs_type, "ext4");
        assert_eq!(entry.source, "/dev/sdb1");
    }

    #[test]
    fn parse_mountinfo_line_rejects_garbage() {
        assert!(parse_mountinfo_line("").is_none());
        assert!(parse_mountinfo_line("1 2 3").is_none());
        assert!(parse_mountinfo_line("1 2 3 / /mnt rw -").is_none());
    }

    #[test]
    fn covering_mount_picks_the_longest_prefix() {
        let mounts = vec![
            MountEntry {
                mount_point: "/".into(),
                fs_type: "ext4".into(),
                source: "/dev/sda2".into(),
                options: "rw".into(),
            },
            MountEntry {
                mount_point: "/mnt/hdd2".into(),
                fs_type: "ext4".into(),
                source: "/dev/sdb1".into(),
                options: "rw".into(),
            },
        ];
        assert_eq!(
            covering_mount(&mounts, Path::new("/mnt/hdd2/DATA"))
                .unwrap()
                .mount_point,
            "/mnt/hdd2"
        );
        assert_eq!(
            covering_mount(&mounts, Path::new("/etc/rast"))
                .unwrap()
                .mount_point,
            "/"
        );
        // A sibling prefix must not match: /mnt/hdd2x is covered by /, not /mnt/hdd2.
        assert_eq!(
            covering_mount(&mounts, Path::new("/mnt/hdd2x"))
                .unwrap()
                .mount_point,
            "/"
        );
    }

    #[test]
    fn forbidden_and_write_rules() {
        assert!(forbidden_host_path(Path::new("/proc")));
        assert!(forbidden_host_path(Path::new("/sys/kernel")));
        assert!(forbidden_host_path(Path::new("/dev")));
        assert!(!forbidden_host_path(Path::new("/mnt/hdd2")));
        assert!(!forbidden_host_path(Path::new("/DATA")));
        let data = Path::new("/var/lib/rast");
        let storage = Path::new("/srv/rast");
        assert!(!host_path_write_allowed(Path::new("/"), data, storage));
        assert!(!host_path_write_allowed(Path::new("/etc"), data, storage));
        assert!(!host_path_write_allowed(
            Path::new("/srv/rast"),
            data,
            storage
        ));
        assert!(!host_path_write_allowed(
            Path::new("/srv/rast/shared"),
            data,
            storage
        ));
        assert!(host_path_write_allowed(
            Path::new("/mnt/hdd2"),
            data,
            storage
        ));
        assert!(host_path_write_allowed(Path::new("/DATA"), data, storage));
    }

    fn fixture_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir(dir.path().join("sub")).expect("mkdir sub");
        fs::write(dir.path().join("sub").join("file.txt"), b"hello").expect("write file");
        fs::write(dir.path().join("top.txt"), b"top").expect("write top");
        dir
    }

    #[test]
    fn resolve_host_path_accepts_plain_paths() {
        let dir = fixture_tree();
        let resolved = resolve_host_path(dir.path(), "/sub/file.txt").expect("resolves");
        assert!(resolved.is_file());
        let resolved = resolve_host_path(dir.path(), "/").expect("root resolves");
        assert!(resolved.is_dir());
    }

    #[test]
    fn resolve_host_path_rejects_traversal_and_escapes() {
        let dir = fixture_tree();
        assert!(resolve_host_path(dir.path(), "/../etc/passwd").is_err());
        assert!(resolve_host_path(dir.path(), "/sub/../../etc").is_err());
        assert!(resolve_host_path(dir.path(), "relative").is_err());
        assert!(resolve_host_path(dir.path(), "/sub\\file.txt").is_err());
        assert!(resolve_host_path(dir.path(), "/nope/missing").is_err());
    }

    #[test]
    fn resolve_host_path_refuses_symlinks() {
        let dir = fixture_tree();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", dir.path().join("escape")).expect("symlink");
        assert!(resolve_host_path(dir.path(), "/escape/passwd").is_err());
        assert!(resolve_host_path(dir.path(), "/escape").is_err());
    }

    #[test]
    fn list_host_entries_sorts_dirs_first() {
        let dir = fixture_tree();
        let (entries, total, truncated) =
            list_host_entries(dir.path(), "/", 1, 100).expect("lists");
        assert!(!truncated);
        assert_eq!(total, 2);
        assert_eq!(entries[0].kind, "dir");
        assert_eq!(entries[0].name, "sub");
        assert_eq!(entries[1].kind, "file");
        assert_eq!(entries[1].name, "top.txt");
    }

    #[test]
    fn inventory_dtos_serialize_as_camel_case() {
        // The Storage Manager and Host Files frontends read camelCase keys
        // (sizeBytes, mountPoint, partUuid, ...). The DTOs used to serialize
        // snake_case, so every partition read as unmounted with an unknown
        // size and the smoke script's `part["sizeBytes"]` raised KeyError.
        let part = PartitionDto {
            name: "vdc1".to_string(),
            path: "/dev/vdc1".to_string(),
            size_bytes: 1_311_956_992,
            filesystem: None,
            uuid: None,
            part_uuid: Some("abc-1".to_string()),
            mount_point: None,
        };
        let json = serde_json::to_value(&part).expect("serializes");
        assert_eq!(json["sizeBytes"], 1_311_956_992);
        assert_eq!(json["partUuid"], "abc-1");
        assert_eq!(json["mountPoint"], serde_json::Value::Null);
        assert!(json.get("size_bytes").is_none());
        let entry = HostEntryDto {
            name: "top.txt".to_string(),
            path: "/top.txt".to_string(),
            kind: "file".to_string(),
            size_bytes: Some(4),
            modified_ms: Some(1_700_000_000_000),
            target: None,
        };
        let json = serde_json::to_value(&entry).expect("serializes");
        assert_eq!(json["sizeBytes"], 4);
        assert_eq!(json["modifiedMs"], 1_700_000_000_000_i64);
        assert!(json.get("size_bytes").is_none());
    }

    #[tokio::test]
    async fn open_checked_file_reads_a_regular_file() {
        use tokio::io::AsyncReadExt;
        let dir = fixture_tree();
        let target = dir.path().join("sub").join("file.txt");
        let (mut file, len) = open_checked_file(&target).await.expect("opens");
        assert_eq!(len, 5);
        let mut content = Vec::new();
        file.read_to_end(&mut content).await.expect("reads");
        assert_eq!(content, b"hello");
    }

    #[tokio::test]
    async fn open_checked_file_refuses_a_symlink() {
        let dir = fixture_tree();
        let link = dir.path().join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("sub").join("file.txt"), &link)
            .expect("symlink");
        assert!(open_checked_file(&link).await.is_err());
        // A directory is not a downloadable file either.
        assert!(open_checked_file(dir.path()).await.is_err());
        // Missing entirely: not found.
        assert!(open_checked_file(&dir.path().join("nope.txt"))
            .await
            .is_err());
    }

    /// Audit: upstream `e916d19` (`files-bytes-resolved-path-reopen`).
    ///
    /// A name flipped between a real file and a symlink to a secret while
    /// downloads are in flight never yields the secret: the download
    /// opens the checked inode with `O_NOFOLLOW` and refuses anything
    /// else.
    #[tokio::test]
    async fn open_checked_file_never_follows_a_swapped_link() {
        use tokio::io::AsyncReadExt;
        let dir = fixture_tree();
        let secret = dir.path().join("secret.txt");
        fs::write(&secret, b"SECRET OUTSIDE THE ROOT").expect("write secret");
        let target = dir.path().join("swap.txt");
        fs::write(&target, b"real content").expect("write target");

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flipper = {
            let stop = stop.clone();
            let (target, secret) = (target.clone(), secret.clone());
            let scratch = dir.path().join(".scratch");
            let link = dir.path().join(".link");
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = fs::write(&scratch, b"real content");
                    let _ = fs::rename(&scratch, &target);
                    let _ = std::os::unix::fs::symlink(&secret, &link);
                    let _ = fs::rename(&link, &target);
                }
                let _ = fs::remove_file(&link);
            })
        };

        let mut leaked = 0;
        for _ in 0..1000 {
            if let Ok((mut file, _)) = open_checked_file(&target).await {
                let mut content = Vec::new();
                file.read_to_end(&mut content).await.expect("reads");
                if content.windows(6).any(|w| w == b"SECRET") {
                    leaked += 1;
                } else {
                    assert_eq!(content, b"real content");
                }
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        flipper.join().expect("flipper joins");
        assert_eq!(leaked, 0, "the link's target came back {leaked} times");

        // Once the name holds the real file again, it reads as before.
        let _ = fs::remove_file(&target);
        fs::write(&target, b"real content").expect("write target");
        let (mut file, _) = open_checked_file(&target).await.expect("opens");
        let mut content = Vec::new();
        file.read_to_end(&mut content).await.expect("reads");
        assert_eq!(content, b"real content");
    }
}
