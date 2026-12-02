//! The privileged storage helper: `rast storage helper`, run as root from
//! `rast-storage-helper.service`.
//!
//! This is the only process that mounts or unmounts anything. It listens on
//! a Unix socket ([`super::protocol::socket_path`]) that only the RAST
//! service account (and root) may use: the directory and socket belong to
//! its group and every connection's peer uid is checked, exactly like the
//! terminal helper. It accepts only the typed [`Request`] operations, and it
//! re-validates every field — UUID, mountpoint, filesystem, options —
//! against the live system before calling `mount(2)`.
//!
//! The helper never runs a shell, never takes an executable path, and never
//! accepts an arbitrary mount option or an arbitrary absolute path. A mount
//! target is always `/mnt/<name>`, the source is always resolved from
//! `/dev/disk/by-uuid/<uuid>` at call time, and the filesystem type is read
//! back from the device with `blkid` (fixed argv, no shell) before mounting.

use std::{
    ffi::CString,
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{unix::OwnedWriteHalf, UnixListener, UnixStream},
    time::timeout,
};

use super::{
    policy,
    protocol::{
        self, DeviceIdentity, FormattedInfo, MountedInfo, PartitionIdentity, PartitionInfo,
        Request, Response,
    },
};
use crate::{docker::exec::read_line_capped, terminal::helper::passwd_by_name};

/// Longest one request may take to arrive.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

async fn respond_async(writer: &mut OwnedWriteHalf, response: Response) {
    let mut bytes = serde_json::to_vec(&response).unwrap_or_default();
    bytes.push(b'\n');
    let _ = writer.write_all(&bytes).await;
    let _ = writer.flush().await;
}

/// Serve one connection from the web server.
async fn serve_connection(stream: UnixStream) {
    let (read, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read);
    let line = match timeout(
        REQUEST_TIMEOUT,
        read_line_capped(&mut reader, protocol::MAX_LINE),
    )
    .await
    {
        Ok(Ok(Some(line))) => line,
        _ => return,
    };
    let request: Request = match serde_json::from_slice(&line) {
        Ok(request) => request,
        Err(_) => {
            respond_async(
                &mut writer,
                Response::failed("invalid", "malformed request".into()),
            )
            .await;
            return;
        }
    };
    let response = match request {
        Request::Status => Response {
            ok: true,
            code: None,
            message: None,
            version: Some(crate::VERSION.to_string()),
            mounted: None,
            formatted: None,
            partition: None,
        },
        Request::MountExisting {
            operation_id,
            filesystem_uuid,
            mount_point,
            filesystem,
            read_only,
            options,
        } => {
            let request = MountRequest {
                operation_id,
                filesystem_uuid,
                mount_point,
                filesystem,
                read_only,
                options,
            };
            tokio::task::spawn_blocking(move || do_mount(request))
                .await
                .unwrap_or_else(|_| Response::failed("helper_error", "mount task failed".into()))
        }
        Request::Unmount {
            operation_id,
            filesystem_uuid,
            mount_point,
        } => {
            let request = UnmountRequest {
                operation_id,
                filesystem_uuid,
                mount_point,
            };
            tokio::task::spawn_blocking(move || do_unmount(request))
                .await
                .unwrap_or_else(|_| Response::failed("helper_error", "unmount task failed".into()))
        }
        Request::Format {
            operation_id,
            expected,
            filesystem,
            label,
        } => {
            let request = FormatRequest {
                operation_id,
                expected,
                filesystem,
                label,
            };
            tokio::task::spawn_blocking(move || do_format(request))
                .await
                .unwrap_or_else(|_| Response::failed("helper_error", "format task failed".into()))
        }
        Request::PartitionCreate {
            operation_id,
            expected,
            size_bytes,
        } => {
            let request = PartitionCreateRequest {
                operation_id,
                expected,
                size_bytes,
            };
            tokio::task::spawn_blocking(move || do_partition_create(request))
                .await
                .unwrap_or_else(|_| {
                    Response::failed("helper_error", "partition create task failed".into())
                })
        }
        Request::PartitionDelete {
            operation_id,
            expected,
        } => {
            let request = PartitionDeleteRequest {
                operation_id,
                expected,
            };
            tokio::task::spawn_blocking(move || do_partition_delete(request))
                .await
                .unwrap_or_else(|_| {
                    Response::failed("helper_error", "partition delete task failed".into())
                })
        }
    };
    respond_async(&mut writer, response).await;
}

/// Accept connections from `allowed` uids (and root) until `shutdown`.
async fn serve(
    listener: UnixListener,
    allowed_uid: u32,
    shutdown: impl std::future::Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                match stream.peer_cred() {
                    Ok(cred) if cred.uid() == allowed_uid || cred.uid() == 0 => {
                        tokio::spawn(serve_connection(stream));
                    }
                    Ok(cred) => {
                        tracing::warn!(uid = cred.uid(), "refused a storage helper connection from another account");
                    }
                    Err(error) => tracing::warn!(error = %error, "cannot read the peer of a storage helper connection"),
                }
            }
            _ = &mut shutdown => break,
        }
    }
}

struct MountRequest {
    operation_id: String,
    filesystem_uuid: String,
    mount_point: String,
    filesystem: String,
    read_only: bool,
    options: Vec<String>,
}

struct UnmountRequest {
    operation_id: String,
    filesystem_uuid: String,
    mount_point: String,
}

/// Read one `blkid` value (`TYPE`, `UUID`, ...) for a device. Fixed argv,
/// no shell; the device path comes from the by-uuid symlink the helper
/// resolved itself, never from the request. Runs on the blocking mount
/// worker, so this is the synchronous form.
fn blkid_value_sync(device: &Path, tag: &str) -> Option<String> {
    let output = std::process::Command::new("blkid")
        .args(["-o", "value", "-s", tag])
        .arg(device)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Resolve a filesystem UUID to its block device, right now. Errors are a
/// `(code, message)` pair instead of a [`Response`] so the `Err` variant
/// stays small; callers wrap it with [`Response::failed`].
fn resolve_device(filesystem_uuid: &str) -> Result<PathBuf, (String, String)> {
    let link = PathBuf::from("/dev/disk/by-uuid").join(filesystem_uuid);
    let canonical = std::fs::canonicalize(&link).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no device with filesystem UUID {filesystem_uuid}"),
        )
    })?;
    let meta = std::fs::metadata(&canonical).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no device with filesystem UUID {filesystem_uuid}"),
        )
    })?;
    if !meta.file_type().is_block_device() {
        return Err((
            "identity_conflict".to_string(),
            format!("UUID {filesystem_uuid} does not resolve to a block device"),
        ));
    }
    Ok(canonical)
}

/// Is `path` an existing, empty directory? Creates it (0755) when missing.
/// Errors are `(code, message)` pairs, as in [`resolve_device`].
fn ensure_empty_mount_dir(path: &Path) -> Result<(), (String, String)> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err((
                    "mountpoint_conflict".to_string(),
                    format!("mount point {} is a symlink", path.display()),
                ));
            }
            if !meta.is_dir() {
                return Err((
                    "mountpoint_conflict".to_string(),
                    format!("mount point {} is not a directory", path.display()),
                ));
            }
            let mut entries = std::fs::read_dir(path).map_err(|e| {
                (
                    "mountpoint_conflict".to_string(),
                    format!("cannot read mount point {}: {e}", path.display()),
                )
            })?;
            if entries.next().is_some() {
                return Err((
                    "mountpoint_conflict".to_string(),
                    format!(
                        "mount point {} is not empty; mounting would hide its contents",
                        path.display()
                    ),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir(path).map_err(|e| {
                (
                    "mountpoint_conflict".to_string(),
                    format!("cannot create mount point {}: {e}", path.display()),
                )
            })?;
            Ok(())
        }
        Err(e) => Err((
            "mountpoint_conflict".to_string(),
            format!("cannot inspect mount point {}: {e}", path.display()),
        )),
    }
}

fn do_mount(request: MountRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        filesystem_uuid = %request.filesystem_uuid,
        mount_point = %request.mount_point,
        "helper mount requested"
    );
    let uuid = match policy::validate_filesystem_uuid(&request.filesystem_uuid) {
        Ok(uuid) => uuid,
        Err(message) => return Response::failed("identity_conflict", message),
    };
    let mount_point = match policy::validate_mount_point(&request.mount_point) {
        Ok(path) => path,
        Err(message) => return Response::failed("mountpoint_conflict", message),
    };
    if !policy::SUPPORTED_FILESYSTEMS.contains(&request.filesystem.as_str()) {
        return Response::failed(
            "filesystem_unsupported",
            format!(
                "filesystem not supported for mounting: {}",
                request.filesystem
            ),
        );
    }
    let options = match policy::validate_mount_options(&request.options) {
        Ok(options) => options,
        Err(message) => return Response::failed("helper_error", message),
    };

    // Resolve the device and confirm its identity from the disk itself. The
    // server's inventory is a hint; this is the check that counts.
    let device = match resolve_device(&uuid) {
        Ok(device) => device,
        Err((code, message)) => return Response::failed(&code, message),
    };
    // `blkid` runs on the blocking mount worker, so this is the synchronous
    // form (fixed argv, no shell).
    let detected = blkid_value_sync(&device, "TYPE");
    match detected.as_deref() {
        Some(detected) if detected == request.filesystem => {}
        Some(detected) => {
            return Response::failed(
                "identity_conflict",
                format!(
                    "device for UUID {uuid} is {detected}, not {}",
                    request.filesystem
                ),
            );
        }
        None => {
            return Response::failed(
                "identity_conflict",
                format!("cannot identify the filesystem on the device for UUID {uuid}"),
            );
        }
    }
    if blkid_value_sync(&device, "UUID").as_deref() != Some(uuid.as_str()) {
        return Response::failed(
            "identity_conflict",
            format!("device UUID does not match {uuid}"),
        );
    }

    let mounts = crate::host_storage::read_mount_entries();
    if mounts.iter().any(|m| m.source == device.to_string_lossy()) {
        return Response::failed(
            "device_busy",
            format!("device {} is already mounted", device.display()),
        );
    }
    if policy::is_mountpoint(&mounts, &mount_point) {
        return Response::failed(
            "mountpoint_conflict",
            format!("{} is already a mountpoint", mount_point.display()),
        );
    }
    if let Err((code, message)) = ensure_empty_mount_dir(&mount_point) {
        return Response::failed(&code, message);
    }

    let flags = policy::mount_flags(request.read_only, &options);
    let source = CString::new(device.to_string_lossy().as_bytes()).unwrap();
    let target = CString::new(mount_point.to_string_lossy().as_bytes()).unwrap();
    let fstype = CString::new(request.filesystem.as_str()).unwrap();
    let data = CString::new("").unwrap();
    // SAFETY: all four pointers are valid NUL-terminated C strings built
    // from validated inputs; `mount(2)` takes no other pointer.
    let rc = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            fstype.as_ptr(),
            flags,
            data.as_ptr() as *const libc::c_void,
        )
    };
    if rc != 0 {
        let errno = io::Error::last_os_error();
        let code = match errno.raw_os_error() {
            Some(libc::EBUSY) => "device_busy",
            Some(libc::EINVAL) => "helper_error",
            Some(libc::ENODEV) => "filesystem_unsupported",
            Some(libc::EACCES) | Some(libc::EPERM) => "helper_error",
            _ => "helper_error",
        };
        return Response::failed(code, format!("mount failed: {errno}"));
    }

    // Verify against the mount table before claiming success.
    let after = crate::host_storage::read_mount_entries();
    let verified = after.iter().any(|m| {
        m.mount_point == mount_point.to_string_lossy()
            && m.fs_type == request.filesystem
            && same_device(&m.source, &device)
    });
    if !verified {
        let _ = umount_now(&mount_point);
        return Response::failed(
            "helper_error",
            "mount succeeded but verification against the mount table failed".into(),
        );
    }
    Response {
        ok: true,
        code: None,
        message: None,
        version: None,
        mounted: Some(MountedInfo {
            source: device.to_string_lossy().into_owned(),
            mount_point: mount_point.to_string_lossy().into_owned(),
            filesystem: request.filesystem,
            options: policy::describe_flags(request.read_only, &options),
            read_only: request.read_only,
        }),
        formatted: None,
        partition: None,
    }
}

/// Do two device spellings name the same block device? Compares the
/// device number when both paths exist, so `/dev/disk/by-uuid/...` and
/// `/dev/loop0` match.
fn same_device(left: &str, right: &Path) -> bool {
    let left_path = Path::new(left);
    if left_path == right {
        return true;
    }
    let Ok(left_meta) = std::fs::metadata(left_path) else {
        return false;
    };
    let Ok(right_meta) = std::fs::metadata(right) else {
        return false;
    };
    left_meta.dev() == right_meta.dev() && left_meta.rdev() == right_meta.rdev()
}

fn umount_now(target: &Path) -> io::Result<()> {
    let c_target = CString::new(target.to_string_lossy().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad target"))?;
    // SAFETY: `c_target` is a valid NUL-terminated C string.
    let rc = unsafe { libc::umount2(c_target.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn do_unmount(request: UnmountRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        mount_point = %request.mount_point,
        "helper unmount requested"
    );
    let mount_point = match policy::validate_mount_point(&request.mount_point) {
        Ok(path) => path,
        Err(message) => return Response::failed("mountpoint_conflict", message),
    };
    let mounts = crate::host_storage::read_mount_entries();
    let Some(entry) = mounts
        .iter()
        .find(|m| m.mount_point == mount_point.to_string_lossy())
    else {
        return Response::failed(
            "not_mounted",
            format!("{} is not mounted", mount_point.display()),
        );
    };
    // When the device is still there, the mounted source must be the one the
    // operation names; when it is gone, unmount by mountpoint (stale mount
    // cleanup) instead of refusing.
    if !request.filesystem_uuid.is_empty() {
        if let Ok(uuid) = policy::validate_filesystem_uuid(&request.filesystem_uuid) {
            if let Ok(device) = resolve_device(&uuid) {
                if !same_device(&entry.source, &device) {
                    return Response::failed(
                        "identity_conflict",
                        format!(
                            "mounted source at {} is not the device for UUID {uuid}",
                            mount_point.display()
                        ),
                    );
                }
            }
        }
    }
    let children = policy::child_mounts(&mounts, &mount_point);
    if !children.is_empty() {
        return Response::failed(
            "mount_in_use",
            format!(
                "{} has {} mounted filesystem(s) below it; unmount those first",
                mount_point.display(),
                children.len()
            ),
        );
    }
    if let Err(e) = umount_now(&mount_point) {
        let code = match e.raw_os_error() {
            Some(libc::EBUSY) => "mount_in_use",
            Some(libc::EINVAL) => "not_mounted",
            _ => "helper_error",
        };
        return Response::failed(code, format!("unmount failed: {e}"));
    }
    let after = crate::host_storage::read_mount_entries();
    if policy::is_mountpoint(&after, &mount_point) {
        return Response::failed(
            "helper_error",
            "unmount reported success but the mountpoint is still mounted".into(),
        );
    }
    Response::ok()
}

// ---------------------------------------------------------------------------
// Tahap 4 — format / partition. Same rules as mount: typed requests, fixed
// argv, no shell, identity re-verified from the disk itself. These are the
// only operations that destroy data, and they refuse a target that is
// mounted or whose identity no longer matches, instead of touching it.
// ---------------------------------------------------------------------------

struct FormatRequest {
    operation_id: String,
    expected: PartitionIdentity,
    filesystem: String,
    label: Option<String>,
}

struct PartitionCreateRequest {
    operation_id: String,
    expected: DeviceIdentity,
    size_bytes: u64,
}

struct PartitionDeleteRequest {
    operation_id: String,
    expected: PartitionIdentity,
}

/// All `blkid -o export` tags for a device (`TYPE`, `UUID`, `PARTUUID`,
/// ...). Fixed argv, no shell.
fn blkid_export_sync(device: &Path) -> Option<std::collections::HashMap<String, String>> {
    let output = std::process::Command::new("blkid")
        .args(["-o", "export"])
        .arg(device)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.to_string(), value.to_string());
        }
    }
    Some(map)
}

/// One sysfs text file, trimmed. `None` when unreadable.
fn sysfs_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The block-device spelling of partition `number` on `disk`:
/// `/dev/nvme0n1p2` when the disk name ends in a digit, `/dev/sdb1`
/// otherwise — the kernel's own naming rule.
fn partition_device_path(disk: &Path, number: u32) -> PathBuf {
    let name = disk.file_name().unwrap_or_default().to_string_lossy();
    if name.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        disk.with_file_name(format!("{name}p{number}"))
    } else {
        disk.with_file_name(format!("{name}{number}"))
    }
}

/// Is the partition named `name` (`sdb1`) currently mounted? The mount
/// table is the only authority here.
fn partition_is_mounted(device: &Path) -> bool {
    crate::host_storage::read_mount_entries()
        .iter()
        .any(|m| same_device(&m.source, device))
}

/// Verify a partition identity from the disk itself: the device exists
/// and is a block device, its size and (when supplied) PARTUUID,
/// filesystem UUID and disk serial all match. Returns the partition's
/// device path. A mismatch is `identity_conflict` and nothing is written.
fn verify_partition_identity(expected: &PartitionIdentity) -> Result<PathBuf, (String, String)> {
    let disk = policy::validate_device_path(&expected.device_path)
        .map_err(|message| ("identity_conflict".to_string(), message))?;
    let number = policy::validate_partition_number(expected.partition_number)
        .map_err(|message| ("identity_conflict".to_string(), message))?;
    let part_path = partition_device_path(&disk, number);
    let canonical = std::fs::canonicalize(&part_path).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no partition {} on {}", number, disk.display()),
        )
    })?;
    let meta = std::fs::metadata(&canonical).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no partition {} on {}", number, disk.display()),
        )
    })?;
    if !meta.file_type().is_block_device() {
        return Err((
            "identity_conflict".to_string(),
            format!("{} is not a block device", part_path.display()),
        ));
    }
    let disk_name = disk
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let part_name = part_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let sectors: u64 = sysfs_text(&PathBuf::from(format!(
        "/sys/block/{disk_name}/{part_name}/size"
    )))
    .and_then(|value| value.parse().ok())
    .ok_or_else(|| {
        (
            "identity_conflict".to_string(),
            format!("cannot read the size of {}", part_path.display()),
        )
    })?;
    let sector_size: u64 = sysfs_text(&PathBuf::from(format!(
        "/sys/block/{disk_name}/queue/logical_block_size"
    )))
    .and_then(|value| value.parse().ok())
    .unwrap_or(512);
    if sectors.saturating_mul(sector_size) != expected.size_bytes {
        return Err((
            "identity_conflict".to_string(),
            format!(
                "partition {} on {} is {} bytes now, not {}",
                number,
                disk.display(),
                sectors.saturating_mul(sector_size),
                expected.size_bytes
            ),
        ));
    }
    if let Some(serial) = &expected.device_serial {
        let actual = sysfs_text(&PathBuf::from(format!(
            "/sys/block/{disk_name}/device/serial"
        )));
        if actual.as_deref() != Some(serial.as_str()) {
            return Err((
                "identity_conflict".to_string(),
                format!("disk {} serial no longer matches", disk.display()),
            ));
        }
    }
    let tags = blkid_export_sync(&canonical).unwrap_or_default();
    if let Some(part_uuid) = &expected.part_uuid {
        if tags.get("PARTUUID").map(String::as_str) != Some(part_uuid.as_str()) {
            return Err((
                "identity_conflict".to_string(),
                format!("partition {} PARTUUID no longer matches", number),
            ));
        }
    }
    if let Some(fs_uuid) = &expected.filesystem_uuid {
        if tags.get("UUID").map(String::as_str) != Some(fs_uuid.as_str()) {
            return Err((
                "identity_conflict".to_string(),
                format!("partition {} filesystem UUID no longer matches", number),
            ));
        }
    }
    Ok(canonical)
}

/// Verify a whole-disk identity: the path is a block device, it is a disk
/// (not a partition — partitions carry a `partition` file in sysfs), its
/// size and (when supplied) serial match. Returns the disk path and its
/// sysfs name.
fn verify_device_identity(
    expected: &DeviceIdentity,
) -> Result<(PathBuf, String), (String, String)> {
    let disk = policy::validate_device_path(&expected.device_path)
        .map_err(|message| ("identity_conflict".to_string(), message))?;
    let canonical = std::fs::canonicalize(&disk).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no device at {}", disk.display()),
        )
    })?;
    let meta = std::fs::metadata(&canonical).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no device at {}", disk.display()),
        )
    })?;
    if !meta.file_type().is_block_device() {
        return Err((
            "identity_conflict".to_string(),
            format!("{} is not a block device", disk.display()),
        ));
    }
    let name = disk
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if std::fs::metadata(format!("/sys/block/{name}/partition")).is_ok() {
        return Err((
            "identity_conflict".to_string(),
            format!("{} is a partition, not a whole disk", disk.display()),
        ));
    }
    let sectors: u64 = sysfs_text(&PathBuf::from(format!("/sys/block/{name}/size")))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            (
                "identity_conflict".to_string(),
                format!("cannot read the size of {}", disk.display()),
            )
        })?;
    let sector_size: u64 = sysfs_text(&PathBuf::from(format!(
        "/sys/block/{name}/queue/logical_block_size"
    )))
    .and_then(|value| value.parse().ok())
    .unwrap_or(512);
    if sectors.saturating_mul(sector_size) != expected.size_bytes {
        return Err((
            "identity_conflict".to_string(),
            format!(
                "disk {} is {} bytes now, not {}",
                disk.display(),
                sectors.saturating_mul(sector_size),
                expected.size_bytes
            ),
        ));
    }
    if let Some(serial) = &expected.device_serial {
        let actual = sysfs_text(&PathBuf::from(format!("/sys/block/{name}/device/serial")));
        if actual.as_deref() != Some(serial.as_str()) {
            return Err((
                "identity_conflict".to_string(),
                format!("disk {} serial no longer matches", disk.display()),
            ));
        }
    }
    Ok((canonical, name))
}

/// One row of `sfdisk --dump`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PartitionRow {
    number: u32,
    start: u64,
    size: u64,
    type_id: String,
    uuid: Option<String>,
}

/// A parsed partition table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PartitionTable {
    label: String,
    first_lba: u64,
    last_lba: u64,
    sector_size: u64,
    partitions: Vec<PartitionRow>,
}

/// Parse `sfdisk --dump` output. Pure function, unit-tested. Header lines
/// are `key: value`; partition lines are
/// `/dev/sdb1 : start=..., size=..., type=..., uuid=...` (the uuid only
/// exists on GPT). A dump without a `label:` line is not a partition
/// table.
fn parse_sfdisk_dump(device: &Path, text: &str) -> Result<PartitionTable, (String, String)> {
    let mut label: Option<String> = None;
    let mut first_lba: Option<u64> = None;
    let mut last_lba: Option<u64> = None;
    let mut sector_size: u64 = 512;
    let mut partitions: Vec<PartitionRow> = Vec::new();
    let device_str = device.to_string_lossy();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            let value = value.trim();
            match key {
                "label" => label = Some(value.to_string()),
                "first-lba" => first_lba = value.parse().ok(),
                "last-lba" => last_lba = value.parse().ok(),
                "sector-size" => sector_size = value.parse().unwrap_or(512),
                _ => {}
            }
            // A partition line also has a colon, but its key is the device
            // path (e.g. `/dev/sdb1`); handle it below instead.
            if let Some(number) = partition_number_from_dump_line(device, key) {
                let mut start: Option<u64> = None;
                let mut size: Option<u64> = None;
                let mut type_id: Option<String> = None;
                let mut uuid: Option<String> = None;
                for field in value.split(',') {
                    let field = field.trim();
                    if let Some((fkey, fvalue)) = field.split_once('=') {
                        match fkey.trim() {
                            "start" => start = fvalue.trim().parse().ok(),
                            "size" => size = fvalue.trim().parse().ok(),
                            "type" => type_id = Some(fvalue.trim().to_string()),
                            "uuid" => uuid = Some(fvalue.trim().to_string()),
                            _ => {}
                        }
                    }
                }
                if let (Some(start), Some(size), Some(type_id)) = (start, size, type_id) {
                    partitions.push(PartitionRow {
                        number,
                        start,
                        size,
                        type_id,
                        uuid,
                    });
                }
            }
            continue;
        }
        let _ = device_str;
    }
    let Some(label) = label else {
        return Err((
            "no_partition_table".to_string(),
            format!("{} has no partition table", device.display()),
        ));
    };
    let (Some(first_lba), Some(last_lba)) = (first_lba, last_lba) else {
        return Err((
            "helper_error".to_string(),
            "cannot parse the partition table bounds".into(),
        ));
    };
    partitions.sort_by_key(|row| row.number);
    Ok(PartitionTable {
        label,
        first_lba,
        last_lba,
        sector_size,
        partitions,
    })
}

/// The partition number of a dump line whose left side is a device path
/// under `device` (`/dev/sdb1` → 1, `/dev/nvme0n1p2` → 2). `None` for
/// header lines and other devices.
fn partition_number_from_dump_line(device: &Path, left: &str) -> Option<u32> {
    let device_str = device.to_string_lossy();
    let rest = left.strip_prefix(device_str.as_ref())?;
    let rest = rest.strip_prefix('p').unwrap_or(rest);
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Read the partition table of `device` with `sfdisk --dump` (fixed argv,
/// no shell). A missing `sfdisk` is `tool_missing`, not a generic error,
/// so the admin knows which package to install.
fn read_partition_table(device: &Path) -> Result<PartitionTable, (String, String)> {
    let output = run_tool(
        "sfdisk",
        &["--dump", &device.to_string_lossy()],
        &[],
        "helper_error",
    )?;
    let text = String::from_utf8_lossy(&output.stdout);
    parse_sfdisk_dump(device, &text)
}

/// Run a command with fixed argv and an optional stdin payload, capturing
/// output. Missing binary → `tool_missing`; non-zero exit → `code` with
/// the last stderr line (tool errors name device paths only — safe to
/// show an administrator).
fn run_tool(
    binary: &str,
    args: &[&str],
    stdin: &[u8],
    code: &str,
) -> Result<std::process::Output, (String, String)> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = match Command::new(binary)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err((
                "tool_missing".to_string(),
                format!("{binary} is not installed on this host"),
            ));
        }
        Err(e) => {
            return Err((
                "helper_error".to_string(),
                format!("cannot run {binary}: {e}"),
            ));
        }
    };
    if !stdin.is_empty() {
        if let Some(mut input) = child.stdin.take() {
            let _ = input.write_all(stdin);
        }
    }
    let output = child.wait_with_output().map_err(|e| {
        (
            "helper_error".to_string(),
            format!("cannot run {binary}: {e}"),
        )
    })?;
    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("command failed")
            .trim();
        let last: String = last.chars().take(200).collect();
        Err((code.to_string(), format!("{binary} failed: {last}")))
    }
}

/// `mkfs` argv for a filesystem. `None` for an unsupported filesystem
/// (the caller maps that to `filesystem_unsupported`).
fn mkfs_argv(
    filesystem: &str,
    label: &Option<String>,
    device: &Path,
) -> Option<(String, Vec<String>)> {
    let device = device.to_string_lossy().into_owned();
    let (binary, mut args) = match filesystem {
        "ext4" => ("mkfs.ext4".to_string(), vec!["-F".to_string()]),
        "xfs" => ("mkfs.xfs".to_string(), vec!["-f".to_string()]),
        "btrfs" => ("mkfs.btrfs".to_string(), vec!["-f".to_string()]),
        "vfat" => ("mkfs.vfat".to_string(), vec![]),
        "exfat" => ("mkfs.exfat".to_string(), vec![]),
        _ => return None,
    };
    match filesystem {
        "ext4" | "xfs" | "btrfs" => {
            if let Some(label) = label {
                args.push("-L".into());
                args.push(label.clone());
            }
        }
        "vfat" | "exfat" => {
            if let Some(label) = label {
                args.push("-n".into());
                args.push(label.clone());
            }
        }
        _ => {}
    }
    args.push(device);
    Some((binary, args))
}

fn do_format(request: FormatRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        device = %request.expected.device_path,
        partition = %request.expected.partition_number,
        filesystem = %request.filesystem,
        "helper format requested"
    );
    if !policy::SUPPORTED_FILESYSTEMS.contains(&request.filesystem.as_str()) {
        return Response::failed(
            "filesystem_unsupported",
            format!(
                "filesystem not supported for formatting: {}",
                request.filesystem
            ),
        );
    }
    let label = match policy::validate_format_label(
        &request.filesystem,
        request.label.as_deref().unwrap_or(""),
    ) {
        Ok(label) => label,
        Err(message) => return Response::failed("helper_error", message),
    };
    let part_path = match verify_partition_identity(&request.expected) {
        Ok(path) => path,
        Err((code, message)) => return Response::failed(&code, message),
    };
    if partition_is_mounted(&part_path) {
        return Response::failed(
            "target_mounted",
            format!(
                "{} is mounted; unmount it before formatting",
                part_path.display()
            ),
        );
    }
    let Some((binary, args)) = mkfs_argv(&request.filesystem, &label, &part_path) else {
        return Response::failed(
            "filesystem_unsupported",
            format!(
                "filesystem not supported for formatting: {}",
                request.filesystem
            ),
        );
    };
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err((code, message)) = run_tool(&binary, &arg_refs, &[], "format_failed") {
        return Response::failed(&code, message);
    }
    // Verify the new filesystem before claiming success: the type must be
    // the one requested and a fresh UUID must exist.
    let tags = blkid_export_sync(&part_path).unwrap_or_default();
    match tags.get("TYPE").map(String::as_str) {
        Some(detected) if detected == request.filesystem => {}
        Some(detected) => {
            return Response::failed(
                "format_failed",
                format!(
                    "filesystem after format is {detected}, not {}",
                    request.filesystem
                ),
            );
        }
        None => {
            return Response::failed(
                "format_failed",
                "cannot identify the filesystem after format".into(),
            );
        }
    }
    let Some(filesystem_uuid) = tags.get("UUID").cloned() else {
        return Response::failed("format_failed", "no filesystem UUID after format".into());
    };
    Response {
        ok: true,
        code: None,
        message: None,
        version: None,
        mounted: None,
        formatted: Some(FormattedInfo {
            filesystem: request.filesystem,
            filesystem_uuid,
            part_uuid: tags.get("PARTUUID").cloned(),
        }),
        partition: None,
    }
}

/// GPT type UUID for a Linux filesystem partition; MBR uses type `83`.
const GPT_LINUX_FILESYSTEM: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

fn do_partition_create(request: PartitionCreateRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        device = %request.expected.device_path,
        size_bytes = %request.size_bytes,
        "helper partition create requested"
    );
    if let Err(message) = policy::validate_partition_size(request.size_bytes, u64::MAX) {
        return Response::failed("helper_error", message);
    }
    let (disk, _name) = match verify_device_identity(&request.expected) {
        Ok(pair) => pair,
        Err((code, message)) => return Response::failed(&code, message),
    };
    let table = match read_partition_table(&disk) {
        Ok(table) => table,
        Err((code, message)) => return Response::failed(&code, message),
    };
    if table.label != "gpt" && table.label != "dos" {
        return Response::failed(
            "partition_failed",
            format!("unsupported partition table type: {}", table.label),
        );
    }
    if table.label == "dos" {
        if table.partitions.len() >= 4 {
            return Response::failed(
                "partition_failed",
                "MBR disk already has 4 primary partitions".into(),
            );
        }
        if table
            .partitions
            .iter()
            .any(|row| matches!(row.type_id.to_ascii_lowercase().as_str(), "5" | "0f" | "85"))
        {
            return Response::failed(
                "partition_failed",
                "disks with an extended partition are not supported".into(),
            );
        }
    }
    let spans: Vec<(u64, u64)> = table
        .partitions
        .iter()
        .map(|row| (row.start, row.size))
        .collect();
    let gaps = policy::free_gaps(&spans, table.first_lba, table.last_lba);
    let Some(&(gap_start, gap_size)) = gaps.iter().max_by_key(|&(_, size)| size) else {
        return Response::failed("no_free_space", "disk has no free space".into());
    };
    let sector_size = table.sector_size.max(1);
    let align_sectors = policy::MIN_PARTITION_BYTES / sector_size;
    let start = gap_start.div_ceil(align_sectors) * align_sectors;
    let sectors = request.size_bytes / sector_size;
    if start < gap_start || start.saturating_add(sectors) > gap_start + gap_size {
        return Response::failed(
            "no_free_space",
            "no free space large enough for the requested size at a 1 MiB boundary".into(),
        );
    }
    let type_id = if table.label == "gpt" {
        GPT_LINUX_FILESYSTEM.to_string()
    } else {
        "83".to_string()
    };
    let script = format!("{start}, {sectors}, {type_id}\n");
    if let Err((code, message)) = run_tool(
        "sfdisk",
        &[&disk.to_string_lossy()],
        script.as_bytes(),
        "partition_failed",
    ) {
        return Response::failed(&code, message);
    }
    // Re-read the table: the new partition is the one at the start sector
    // we asked for.
    let after = match read_partition_table(&disk) {
        Ok(table) => table,
        Err((code, message)) => return Response::failed(&code, message),
    };
    let Some(row) = after.partitions.iter().find(|row| row.start == start) else {
        return Response::failed(
            "partition_failed",
            "partition was created but cannot be found in the new table".into(),
        );
    };
    Response {
        ok: true,
        code: None,
        message: None,
        version: None,
        mounted: None,
        formatted: None,
        partition: Some(PartitionInfo {
            device_path: disk.to_string_lossy().into_owned(),
            partition_number: row.number,
            part_uuid: row.uuid.clone(),
            size_bytes: row.size * sector_size,
        }),
    }
}

fn do_partition_delete(request: PartitionDeleteRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        device = %request.expected.device_path,
        partition = %request.expected.partition_number,
        "helper partition delete requested"
    );
    let part_path = match verify_partition_identity(&request.expected) {
        Ok(path) => path,
        Err((code, message)) => return Response::failed(&code, message),
    };
    if partition_is_mounted(&part_path) {
        return Response::failed(
            "target_mounted",
            format!(
                "{} is mounted; unmount it before deleting",
                part_path.display()
            ),
        );
    }
    let disk = match policy::validate_device_path(&request.expected.device_path) {
        Ok(path) => path,
        Err(message) => return Response::failed("identity_conflict", message),
    };
    let number = request.expected.partition_number.to_string();
    if let Err((code, message)) = run_tool(
        "sfdisk",
        &["--delete", &disk.to_string_lossy(), &number],
        &[],
        "partition_failed",
    ) {
        return Response::failed(&code, message);
    }
    let after = match read_partition_table(&disk) {
        Ok(table) => table,
        Err((code, message)) => return Response::failed(&code, message),
    };
    if after
        .partitions
        .iter()
        .any(|row| row.number == request.expected.partition_number)
    {
        return Response::failed(
            "partition_failed",
            "partition is still present in the table".into(),
        );
    }
    Response {
        ok: true,
        code: None,
        message: None,
        version: None,
        mounted: None,
        formatted: None,
        partition: Some(PartitionInfo {
            device_path: disk.to_string_lossy().into_owned(),
            partition_number: request.expected.partition_number,
            part_uuid: request.expected.part_uuid.clone(),
            size_bytes: request.expected.size_bytes,
        }),
    }
}

/// `rast storage helper`: run the helper (as root, from
/// rast-storage-helper.service).
pub async fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let socket = protocol::socket_path();
    let peer_name = std::env::var("RAST_STORAGE_HELPER_PEER_USER")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| protocol::DEFAULT_PEER_USER.into());
    let peer = passwd_by_name(&peer_name).ok_or_else(|| {
        format!("account {peer_name} (RAST_STORAGE_HELPER_PEER_USER) does not exist")
    })?;
    // SAFETY: geteuid never fails.
    let root = unsafe { libc::geteuid() } == 0;
    if !root {
        return Err(
            "the storage helper must run as root (mount needs CAP_SYS_ADMIN); start it from rast-storage-helper.service".into(),
        );
    }

    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
        std::os::unix::fs::chown(dir, Some(0), Some(peer.gid))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&socket) {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() {
            return Err(format!("{} exists and is not a socket", socket.display()).into());
        }
        std::fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;
    std::os::unix::fs::chown(&socket, Some(0), Some(peer.gid))?;
    tracing::info!(
        socket = %socket.display(),
        peer = %peer_name,
        "storage helper listening"
    );

    let shutdown = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    };
    serve(listener, peer.uid, shutdown).await;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_device_matches_by_number() {
        // /dev/null exists on every Linux host; the spelling differs but the
        // device is the same.
        assert!(same_device("/dev/null", Path::new("/dev/null")));
        assert!(!same_device("/dev/null", Path::new("/dev/zero")));
    }

    #[test]
    fn mount_dir_must_be_empty() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(ensure_empty_mount_dir(&empty).is_ok());
        std::fs::write(empty.join("file"), b"x").unwrap();
        assert!(ensure_empty_mount_dir(&empty).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&empty, &link).unwrap();
        assert!(ensure_empty_mount_dir(&link).is_err());
    }

    #[test]
    fn sfdisk_dump_parses_gpt_and_dos() {
        let gpt = "label: gpt\nlabel-id: 11111111-2222-3333-4444-555555555555\ndevice: /dev/sdb\nunit: sectors\nfirst-lba: 34\nlast-lba: 976773134\nsector-size: 512\n\n/dev/sdb1 : start=        2048, size=     1024000, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, uuid=AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE, name=\"root\"\n/dev/sdb2 : start=     1026048, size=     2048000, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, uuid=BBBBBBBB-CCCC-DDDD-EEEE-FFFFFFFFFFFF\n";
        let table = parse_sfdisk_dump(Path::new("/dev/sdb"), gpt).unwrap();
        assert_eq!(table.label, "gpt");
        assert_eq!(table.first_lba, 34);
        assert_eq!(table.last_lba, 976773134);
        assert_eq!(table.partitions.len(), 2);
        assert_eq!(table.partitions[0].number, 1);
        assert_eq!(table.partitions[0].start, 2048);
        assert_eq!(table.partitions[0].size, 1024000);
        assert_eq!(
            table.partitions[0].uuid.as_deref(),
            Some("AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE")
        );
        let dos = "label: dos\nlabel-id: 0x12345678\ndevice: /dev/sdc\nunit: sectors\nfirst-lba: 2048\nlast-lba: 312581807\nsector-size: 512\n\n/dev/sdc1 : start=        2048, size=    10240000, type=83, bootable\n";
        let table = parse_sfdisk_dump(Path::new("/dev/sdc"), dos).unwrap();
        assert_eq!(table.label, "dos");
        assert_eq!(table.partitions[0].type_id, "83");
        assert_eq!(table.partitions[0].uuid, None);
        // No label line at all is not a table.
        assert!(parse_sfdisk_dump(Path::new("/dev/sdb"), "first-lba: 34\n").is_err());
    }

    #[test]
    fn partition_device_path_follows_kernel_naming() {
        assert_eq!(
            partition_device_path(Path::new("/dev/sdb"), 1),
            PathBuf::from("/dev/sdb1")
        );
        assert_eq!(
            partition_device_path(Path::new("/dev/nvme0n1"), 2),
            PathBuf::from("/dev/nvme0n1p2")
        );
        assert_eq!(
            partition_device_path(Path::new("/dev/mmcblk0"), 1),
            PathBuf::from("/dev/mmcblk0p1")
        );
    }
}
