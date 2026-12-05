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
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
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
        Request, Response, SmartHealthInfo, SmbShareSpec, SmbStatusInfo,
    },
    smb,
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
            version: Some(crate::VERSION.to_string()),
            ..Response::ok()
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
        Request::SmbStatus => tokio::task::spawn_blocking(do_smb_status)
            .await
            .unwrap_or_else(|_| Response::failed("helper_error", "smb status task failed".into())),
        Request::SmbApplyConfig {
            operation_id,
            shares,
        } => tokio::task::spawn_blocking(move || do_smb_apply_config(operation_id, shares))
            .await
            .unwrap_or_else(|_| Response::failed("helper_error", "smb apply task failed".into())),
        Request::SmbSetPassword {
            operation_id,
            username,
            password,
        } => tokio::task::spawn_blocking(move || {
            do_smb_set_password(operation_id, username, password)
        })
        .await
        .unwrap_or_else(|_| Response::failed("helper_error", "smb password task failed".into())),
        Request::SmbDisableUser {
            operation_id,
            username,
        } => tokio::task::spawn_blocking(move || do_smb_disable_user(operation_id, username))
            .await
            .unwrap_or_else(|_| {
                Response::failed("helper_error", "smb disable user task failed".into())
            }),
        Request::DiskSmart { expected } => {
            tokio::task::spawn_blocking(move || do_disk_smart(expected))
                .await
                .unwrap_or_else(|_| {
                    Response::failed("helper_error", "disk smart task failed".into())
                })
        }
        Request::CasaosAdoptionSource { app } => tokio::task::spawn_blocking(move || {
            match super::casaos_source::read(&app) {
                Ok(source) => Response {
                    casaos_source: source,
                    ..Response::ok()
                },
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::InvalidInput
                            | std::io::ErrorKind::InvalidData
                    ) =>
                {
                    Response::failed(
                        "unsafe_casaos_source",
                        "cannot safely read native CasaOS configuration".into(),
                    )
                }
                Err(_) => Response::failed("helper_error", "CasaOS source read failed".into()),
            }
        })
        .await
        .unwrap_or_else(|_| Response::failed("helper_error", "CasaOS source read failed".into())),
        Request::RecoveryEvidence => tokio::task::spawn_blocking(|| Response {
            recovery_evidence: Some(super::recovery_evidence::verify_configured()),
            ..Response::ok()
        })
        .await
        .unwrap_or_else(|_| {
            Response::failed("helper_error", "recovery verification failed".into())
        }),
        Request::BackupData {
            backup_dir,
            archive_name,
            excludes,
        } => match std::env::var_os("RAST_BACKUP_DIR").filter(|path| !path.is_empty()) {
            Some(configured) if Path::new(&configured) == Path::new(&backup_dir) => {
                let backup_dir = PathBuf::from(backup_dir);
                tokio::task::spawn_blocking(move || {
                    do_backup_data(&backup_dir, &archive_name, &excludes)
                })
                .await
                .unwrap_or_else(|_| {
                    Response::failed("helper_error", "data backup task failed".into())
                })
            }
            _ => Response::failed(
                "invalid",
                "backup directory does not match configured RAST backup path".into(),
            ),
        },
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
        mounted: Some(MountedInfo {
            source: device.to_string_lossy().into_owned(),
            mount_point: mount_point.to_string_lossy().into_owned(),
            filesystem: request.filesystem,
            options: policy::describe_flags(request.read_only, &options),
            read_only: request.read_only,
        }),
        ..Response::ok()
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
        formatted: Some(FormattedInfo {
            filesystem: request.filesystem,
            filesystem_uuid,
            part_uuid: tags.get("PARTUUID").cloned(),
        }),
        ..Response::ok()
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
        partition: Some(PartitionInfo {
            device_path: disk.to_string_lossy().into_owned(),
            partition_number: row.number,
            part_uuid: row.uuid.clone(),
            size_bytes: row.size * sector_size,
        }),
        ..Response::ok()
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
        partition: Some(PartitionInfo {
            device_path: disk.to_string_lossy().into_owned(),
            partition_number: request.expected.partition_number,
            part_uuid: request.expected.part_uuid.clone(),
            size_bytes: request.expected.size_bytes,
        }),
        ..Response::ok()
    }
}

fn verify_share_dir_no_symlinks(path: &Path) -> Result<(), (String, String)> {
    let mut cur = PathBuf::new();
    for component in path.components() {
        cur.push(component);
        let meta = std::fs::symlink_metadata(&cur).map_err(|e| {
            (
                "mountpoint_conflict".to_string(),
                format!("share path {} is not accessible: {e}", path.display()),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err((
                "mountpoint_conflict".to_string(),
                format!(
                    "share path {} traverses a symlink at {}",
                    path.display(),
                    cur.display()
                ),
            ));
        }
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        (
            "mountpoint_conflict".to_string(),
            format!("share path {} is not accessible: {e}", path.display()),
        )
    })?;
    if !meta.is_dir() {
        return Err((
            "mountpoint_conflict".to_string(),
            format!("share path {} is not a directory", path.display()),
        ));
    }
    Ok(())
}

fn collect_smb_status() -> SmbStatusInfo {
    let main_text = std::fs::read_to_string(smb::MAIN_SMB_CONF_PATH).unwrap_or_default();
    let include_mode = smb::detect_include_mode(&main_text).to_string();
    let rast_conf_exists = Path::new(smb::RAST_SMB_CONF_PATH).exists();
    let casa_conf_exists = Path::new(smb::CASA_SMB_CONF_PATH).exists();

    let service_active = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", "smbd"])
        .status()
        .is_ok_and(|s| s.success());

    let (available, testparm_ok, testparm_error) = match std::process::Command::new("testparm")
        .args(["-s", smb::MAIN_SMB_CONF_PATH])
        .output()
    {
        Ok(out) => {
            if out.status.success() {
                (true, true, None)
            } else {
                let err = String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("testparm failed")
                    .chars()
                    .take(200)
                    .collect();
                (true, false, Some(err))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (
            false,
            false,
            Some("testparm (samba-common-bin) is not installed on this host".into()),
        ),
        Err(e) => (false, false, Some(format!("cannot run testparm: {e}"))),
    };

    SmbStatusInfo {
        available,
        service_active,
        include_mode,
        rast_conf_exists,
        casa_conf_exists,
        testparm_ok,
        testparm_error,
    }
}

fn do_smb_status() -> Response {
    Response {
        smb_status: Some(collect_smb_status()),
        ..Response::ok()
    }
}

fn do_smb_apply_config(operation_id: String, shares: Vec<SmbShareSpec>) -> Response {
    tracing::info!(
        operation_id = %operation_id,
        share_count = shares.len(),
        "helper smb apply requested"
    );

    let rendered = match smb::render_smb_rast_conf(&shares) {
        Ok(text) => text,
        Err(message) => return Response::failed("helper_error", message),
    };

    for share in &shares {
        if let Err((code, message)) = verify_share_dir_no_symlinks(Path::new(&share.path)) {
            return Response::failed(&code, message);
        }
    }

    // Stage and verify syntax with `testparm -s` before writing `/etc/samba/smb.rast.conf`.
    let stage_path = std::env::temp_dir().join(format!(
        "rast-smb-stage-{}-{}.conf",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _stage_guard = TempFileGuard(stage_path.clone());
    {
        use std::io::Write;
        let mut staged = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(e) => {
                return Response::failed("helper_error", format!("cannot stage Samba config: {e}"));
            }
        };
        if let Err(e) = staged.write_all(rendered.as_bytes()) {
            return Response::failed("helper_error", format!("cannot write staged config: {e}"));
        }
        let _ = staged.flush();
    }
    let staged_path = stage_path.to_string_lossy().into_owned();
    if let Err((code, message)) = run_tool("testparm", &["-s", &staged_path], &[], "helper_error") {
        return Response::failed(&code, message);
    }

    // Atomically write `/etc/samba/smb.rast.conf`; never touch `smb.conf` or `smb.casa.conf`.
    let target = Path::new(smb::RAST_SMB_CONF_PATH);
    let Some(parent) = target.parent() else {
        return Response::failed("helper_error", "invalid Samba config path".into());
    };
    if !parent.is_dir() {
        return Response::failed(
            "tool_missing",
            format!("{} does not exist; is Samba installed?", parent.display()),
        );
    }
    let tmp_target = parent.join(format!(".smb.rast.conf.tmp.{}", std::process::id()));
    {
        use std::io::Write;
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_target)
        {
            Ok(f) => f,
            Err(e) => {
                return Response::failed(
                    "helper_error",
                    format!("cannot write {}: {e}", tmp_target.display()),
                );
            }
        };
        if let Err(e) = file.write_all(rendered.as_bytes()) {
            let _ = std::fs::remove_file(&tmp_target);
            return Response::failed("helper_error", format!("write error: {e}"));
        }
        let _ = file.sync_all();
    }
    let _ = std::fs::set_permissions(&tmp_target, std::fs::Permissions::from_mode(0o644));
    if let Err(e) = std::fs::rename(&tmp_target, target) {
        let _ = std::fs::remove_file(&tmp_target);
        return Response::failed(
            "helper_error",
            format!("cannot install {}: {e}", target.display()),
        );
    }

    let status = collect_smb_status();
    if (status.include_mode == "rast" || status.include_mode == "both") && status.service_active {
        if let Err((code, message)) =
            run_tool("systemctl", &["reload", "smbd"], &[], "helper_error")
        {
            return Response::failed(&code, message);
        }
    }

    Response {
        smb_status: Some(collect_smb_status()),
        ..Response::ok()
    }
}

fn do_smb_set_password(operation_id: String, username: String, password: String) -> Response {
    tracing::info!(
        operation_id = %operation_id,
        username = %username,
        "helper smb password update requested"
    );
    let username = match smb::validate_smb_username(&username) {
        Ok(u) => u,
        Err(message) => return Response::failed("helper_error", message),
    };
    let Some(passwd) = passwd_by_name(&username) else {
        return Response::failed(
            "helper_error",
            format!("local Unix user '{username}' does not exist on this host"),
        );
    };
    if passwd.uid < 1000 {
        return Response::failed(
            "helper_error",
            format!("refusing Samba account for system user '{username}' (uid < 1000)"),
        );
    }
    if password.is_empty()
        || password.len() > 128
        || password.contains('\n')
        || password.contains('\r')
        || password.contains('\0')
    {
        return Response::failed(
            "helper_error",
            "SMB password must be 1..128 characters without newline or NUL".into(),
        );
    }
    let stdin_payload = format!("{password}\n{password}\n");
    if let Err((code, message)) = run_tool(
        "smbpasswd",
        &["-s", "-a", &username],
        stdin_payload.as_bytes(),
        "helper_error",
    ) {
        return Response::failed(&code, message);
    }
    if let Err((code, message)) = run_tool("smbpasswd", &["-e", &username], &[], "helper_error") {
        return Response::failed(&code, message);
    }
    Response::ok()
}

fn do_smb_disable_user(operation_id: String, username: String) -> Response {
    tracing::info!(
        operation_id = %operation_id,
        username = %username,
        "helper smb disable user requested"
    );
    let username = match smb::validate_smb_username(&username) {
        Ok(u) => u,
        Err(message) => return Response::failed("helper_error", message),
    };
    let Some(passwd) = passwd_by_name(&username) else {
        return Response::failed(
            "helper_error",
            format!("local Unix user '{username}' does not exist on this host"),
        );
    };
    if passwd.uid < 1000 {
        return Response::failed(
            "helper_error",
            format!("refusing Samba action on system user '{username}' (uid < 1000)"),
        );
    }
    if let Err((code, message)) = run_tool("smbpasswd", &["-d", &username], &[], "helper_error") {
        return Response::failed(&code, message);
    }
    Response::ok()
}

fn parse_smartctl_json(device_path: &str, json_text: &str) -> Result<SmartHealthInfo, String> {
    let val: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| format!("invalid smartctl JSON: {e}"))?;

    let model = val
        .get("model_name")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let serial = val
        .get("serial_number")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let smart_supported = val
        .get("smart_support")
        .and_then(|s| s.get("available"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let smart_enabled = val
        .get("smart_support")
        .and_then(|s| s.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let healthy = val
        .get("smart_status")
        .and_then(|s| s.get("passed"))
        .and_then(|v| v.as_bool());

    let mut temperature_c = val
        .get("temperature")
        .and_then(|t| t.get("current"))
        .and_then(|v| v.as_i64());
    let mut power_on_hours = val
        .get("power_on_time")
        .and_then(|t| t.get("hours"))
        .and_then(|v| v.as_u64());

    let mut reallocated = None;
    let mut pending = None;
    let mut uncorrectable = None;

    if let Some(table) = val
        .get("ata_smart_attributes")
        .and_then(|a| a.get("table"))
        .and_then(|t| t.as_array())
    {
        for attr in table {
            let id = attr.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let raw = attr
                .get("raw")
                .and_then(|r| r.get("value"))
                .and_then(|v| v.as_u64());
            match id {
                5 => reallocated = raw,
                9 if power_on_hours.is_none() => power_on_hours = raw,
                194 if temperature_c.is_none() => temperature_c = raw.map(|v| (v & 0xff) as i64),
                197 => pending = raw,
                198 => uncorrectable = raw,
                _ => {}
            }
        }
    }

    if let Some(nvme) = val.get("nvme_smart_health_information_log") {
        if temperature_c.is_none() {
            temperature_c = nvme.get("temperature").and_then(|v| v.as_i64());
        }
        if power_on_hours.is_none() {
            power_on_hours = nvme.get("power_on_hours").and_then(|v| v.as_u64());
        }
        if uncorrectable.is_none() {
            uncorrectable = nvme.get("media_errors").and_then(|v| v.as_u64());
        }
    }

    let health_word = match healthy {
        Some(true) => "PASSED",
        Some(false) => "FAILED",
        None if !smart_supported => "UNSUPPORTED",
        None => "UNKNOWN",
    };
    let raw_summary = format!(
        "SMART: {health_word}{}{}",
        temperature_c
            .map(|t| format!(", {t}°C"))
            .unwrap_or_default(),
        power_on_hours
            .map(|h| format!(", {h}h"))
            .unwrap_or_default(),
    );

    Ok(SmartHealthInfo {
        device_path: device_path.to_string(),
        model,
        serial,
        smart_supported,
        smart_enabled,
        healthy,
        temperature_c,
        power_on_hours,
        reallocated_sectors: reallocated,
        pending_sectors: pending,
        uncorrectable_sectors: uncorrectable,
        raw_summary,
    })
}

fn do_disk_smart(expected: DeviceIdentity) -> Response {
    let (canonical, _name) = match verify_device_identity(&expected) {
        Ok(pair) => pair,
        Err((code, message)) => return Response::failed(&code, message),
    };
    let output = match std::process::Command::new("smartctl")
        .args(["-j", "-H", "-A"])
        .arg(&canonical)
        .output()
    {
        Ok(out) => out,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Response::failed(
                "tool_missing",
                "smartctl (smartmontools) is not installed on this host".into(),
            );
        }
        Err(e) => {
            return Response::failed("helper_error", format!("cannot run smartctl: {e}"));
        }
    };
    let code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    if (code & 0b11) != 0 && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("smartctl could not open device")
            .chars()
            .take(200)
            .collect();
        return Response::failed("helper_error", msg);
    }
    match parse_smartctl_json(&expected.device_path, &stdout) {
        Ok(info) => Response {
            smart: Some(info),
            ..Response::ok()
        },
        Err(err) => Response::failed("helper_error", err),
    }
}

fn safe_archive_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && name.ends_with(".tar.gz")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !name.starts_with('.')
}

fn hash_reader<R: std::io::Read>(reader: &mut R) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn glob_match(pattern: &str, text: &str, stop_at_slash: bool) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == t[ti] || (p[pi] == '?' && (!stop_at_slash || t[ti] != '/'))) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            if stop_at_slash && t[star_ti] == '/' {
                return false;
            }
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches_data_exclude(relative_under_data: &str, rules: &[String]) -> bool {
    if relative_under_data.is_empty() {
        return false;
    }
    for rule in rules {
        if rule.contains('/') {
            if glob_match(rule, relative_under_data, true)
                || relative_under_data
                    .strip_prefix(rule.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            {
                return true;
            }
        } else if relative_under_data
            .split('/')
            .any(|seg| glob_match(rule, seg, false))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
pub(crate) fn create_data_archive(
    source_root: &Path,
    output_dir: &Path,
    archive_name: &str,
) -> Result<protocol::DataBackupInfo, String> {
    create_data_archive_with_excludes(source_root, output_dir, archive_name, &[])
}

pub(crate) fn create_data_archive_with_excludes(
    source_root: &Path,
    output_dir: &Path,
    archive_name: &str,
    excludes: &[String],
) -> Result<protocol::DataBackupInfo, String> {
    use sha2::Digest;
    use std::io::{Seek, SeekFrom, Write};
    use tar::Builder;

    if !safe_archive_name(archive_name) {
        return Err("invalid /DATA backup archive name".into());
    }
    let normalized_excludes = protocol::normalize_data_excludes(excludes)?;
    let root_meta =
        std::fs::symlink_metadata(source_root).map_err(|e| format!("cannot inspect /DATA: {e}"))?;
    if !root_meta.is_dir() || root_meta.file_type().is_symlink() {
        return Err("/DATA is missing or is not a real directory".into());
    }
    let output_meta = std::fs::symlink_metadata(output_dir)
        .map_err(|e| format!("backup directory unavailable: {e}"))?;
    if !output_meta.is_dir() || output_meta.file_type().is_symlink() {
        return Err("backup output must be a real directory".into());
    }
    if root_meta.dev() == output_meta.dev() {
        return Err("refusing to place /DATA backup on the backed-up filesystem".into());
    }
    let output_dir = std::fs::canonicalize(output_dir)
        .map_err(|e| format!("cannot resolve backup directory: {e}"))?;
    let root_meta =
        std::fs::metadata(source_root).map_err(|e| format!("cannot restat /DATA: {e}"))?;
    let output_meta = std::fs::metadata(&output_dir)
        .map_err(|e| format!("cannot restat backup directory: {e}"))?;
    if root_meta.dev() == output_meta.dev() {
        return Err("backup directory resolves to the /DATA filesystem".into());
    }
    let final_path = output_dir.join(archive_name);
    let temp_path = output_dir.join(format!(
        ".rast-data-{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut finalized = false;
    let result = (|| -> Result<protocol::DataBackupInfo, String> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
            .map_err(|e| format!("cannot create data backup staging file: {e}"))?;
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut archive = Builder::new(encoder);
        let mut entries = Vec::new();
        let mut count = 0u64;
        let mut stack = vec![(source_root.to_path_buf(), PathBuf::from("DATA"))];
        while let Some((source, relative)) = stack.pop() {
            let relative_text = relative
                .to_str()
                .ok_or_else(|| "non-UTF-8 path in /DATA is unsupported".to_string())?
                .replace('\\', "/");
            if relative.is_absolute()
                || relative
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir))
            {
                return Err("unsafe relative path while archiving /DATA".into());
            }
            if let Some(sub_rel) = relative_text.strip_prefix("DATA/") {
                if matches_data_exclude(sub_rel, &normalized_excludes) {
                    continue;
                }
            }
            let meta = std::fs::symlink_metadata(&source)
                .map_err(|e| format!("cannot inspect {}: {e}", source.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink in /DATA at {}", source.display()));
            }
            if meta.is_dir() {
                let mut children = std::fs::read_dir(&source)
                    .map_err(|e| format!("cannot read {}: {e}", source.display()))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("cannot enumerate {}: {e}", source.display()))?;
                children.sort_by_key(|entry| entry.file_name());
                for child in children.into_iter().rev() {
                    stack.push((child.path(), relative.join(child.file_name())));
                }
                continue;
            }
            if !meta.is_file() {
                return Err(format!(
                    "refusing special file in /DATA at {}",
                    source.display()
                ));
            }
            count += 1;
            if count > 2_000_000 {
                return Err("/DATA exceeds the two million file safety limit".into());
            }
            let mut input = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&source)
                .map_err(|e| format!("cannot open {}: {e}", source.display()))?;
            let before = input
                .metadata()
                .map_err(|e| format!("cannot stat file: {e}"))?;
            if !before.is_file() || before.dev() != meta.dev() || before.ino() != meta.ino() {
                return Err(format!(
                    "/DATA entry changed while scanning: {}",
                    source.display()
                ));
            }
            let size = before.len();
            let mut hasher = sha2::Sha256::new();
            let mut hashing_reader = HashingReader::new(&mut input, &mut hasher);
            let mut header = tar::Header::new_gnu();
            header.set_size(size);
            header.set_mode(0o600);
            header.set_cksum();
            archive
                .append_data(&mut header, &relative_text, &mut hashing_reader)
                .map_err(|e| format!("cannot archive {}: {e}", source.display()))?;
            let bytes_read = hashing_reader.bytes_read;
            let after = input
                .metadata()
                .map_err(|e| format!("cannot restat file: {e}"))?;
            if bytes_read != size
                || after.len() != size
                || after.dev() != before.dev()
                || after.ino() != before.ino()
                || after.mtime() != before.mtime()
                || after.mtime_nsec() != before.mtime_nsec()
            {
                return Err(format!(
                    "/DATA file changed while being backed up: {}",
                    source.display()
                ));
            }
            entries.push((relative_text, size, format!("{:x}", hasher.finalize())));
        }
        let manifest = serde_json::json!({
            "format": 1,
            "scope": "data",
            "source": "/DATA",
            "excludes": normalized_excludes,
            "entries": entries.iter().map(|(path, size, sha256)| serde_json::json!({"path": path, "size": size, "sha256": sha256})).collect::<Vec<_>>()
        });
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        archive
            .append_data(&mut header, "manifest-data.json", bytes.as_slice())
            .map_err(|e| format!("cannot append data manifest: {e}"))?;
        let encoder = archive
            .into_inner()
            .map_err(|e| format!("cannot finish tar: {e}"))?;
        let mut file = encoder
            .finish()
            .map_err(|e| format!("cannot finish gzip: {e}"))?;
        file.flush()
            .map_err(|e| format!("cannot flush archive: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("cannot sync archive: {e}"))?;
        let size_bytes = file.metadata().map_err(|e| e.to_string())?.len();
        let mut digest_file = file.try_clone().map_err(|e| e.to_string())?;
        digest_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| e.to_string())?;
        let sha256 = hash_reader(&mut digest_file).map_err(|e| e.to_string())?;
        drop(file);
        if final_path.exists() {
            return Err("data backup archive already exists".into());
        }
        std::fs::hard_link(&temp_path, &final_path)
            .map_err(|e| format!("cannot finalize data backup without replacement: {e}"))?;
        finalized = true;
        std::fs::remove_file(&temp_path)
            .map_err(|e| format!("cannot remove staging archive: {e}"))?;
        let directory = std::fs::File::open(&output_dir).map_err(|e| e.to_string())?;
        directory.sync_all().map_err(|e| e.to_string())?;
        Ok(protocol::DataBackupInfo {
            path: final_path.to_string_lossy().into_owned(),
            size_bytes,
            sha256,
            entries: count,
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
        if finalized {
            let _ = std::fs::remove_file(&final_path);
        }
    }
    result
}

struct HashingReader<'a, R> {
    inner: &'a mut R,
    hasher: &'a mut sha2::Sha256,
    bytes_read: u64,
}

impl<'a, R> HashingReader<'a, R> {
    fn new(inner: &'a mut R, hasher: &'a mut sha2::Sha256) -> Self {
        Self {
            inner,
            hasher,
            bytes_read: 0,
        }
    }
}

impl<R: std::io::Read> std::io::Read for HashingReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        let bytes = self.inner.read(buffer)?;
        self.hasher.update(&buffer[..bytes]);
        self.bytes_read += bytes as u64;
        Ok(bytes)
    }
}

fn do_backup_data(backup_dir: &Path, archive_name: &str, excludes: &[String]) -> Response {
    match create_data_archive_with_excludes(Path::new("/DATA"), backup_dir, archive_name, excludes)
    {
        Ok(info) => Response {
            data_backup: Some(info),
            ..Response::ok()
        },
        Err(message) => Response::failed("helper_error", message),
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
    use sha2::Digest;
    use std::io::{Read, Write};

    #[test]
    fn data_archive_streams_large_files_and_verifies_manifest() {
        let source = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir_in("/dev/shm").unwrap();
        let data = source.path().join("DATA");
        std::fs::create_dir(&data).unwrap();
        let payload = data.join("large.bin");
        let mut file = std::fs::File::create(&payload).unwrap();
        let block = vec![0x5au8; 128 * 1024];
        for _ in 0..16 {
            file.write_all(&block).unwrap();
        }
        drop(file);

        let info = create_data_archive(&data, output.path(), "backup.tar.gz").unwrap();
        assert_eq!(info.entries, 1);
        assert!(info.size_bytes > 0);
        let archive = std::fs::File::open(&info.path).unwrap();
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        let mut files = std::collections::HashMap::new();
        let mut manifest = None;
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().to_string();
            if name == "manifest-data.json" {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                manifest = Some(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap());
            } else {
                let mut hasher = sha2::Sha256::new();
                let mut reader = HashingReader::new(&mut entry, &mut hasher);
                std::io::copy(&mut reader, &mut std::io::sink()).unwrap();
                files.insert(
                    name,
                    (reader.bytes_read, format!("{:x}", hasher.finalize())),
                );
            }
        }
        let manifest = manifest.unwrap();
        let expected = &manifest["entries"][0];
        assert_eq!(
            files.get(expected["path"].as_str().unwrap()).unwrap().0,
            expected["size"].as_u64().unwrap()
        );
        assert_eq!(
            files.get(expected["path"].as_str().unwrap()).unwrap().1,
            expected["sha256"].as_str().unwrap()
        );
    }

    #[test]
    fn data_archive_rejects_symlinks_existing_targets_and_same_device() {
        let source = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir_in("/dev/shm").unwrap();
        let data = source.path().join("DATA");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("file"), b"content").unwrap();

        let existing = output.path().join("exists.tar.gz");
        std::fs::write(&existing, b"keep me").unwrap();
        assert!(create_data_archive(&data, output.path(), "exists.tar.gz").is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");
        assert!(create_data_archive(&data, source.path(), "same-device.tar.gz").is_err());

        let link = data.join("link");
        std::os::unix::fs::symlink(data.join("file"), &link).unwrap();
        assert!(create_data_archive(&data, output.path(), "symlink.tar.gz").is_err());
        assert!(!output.path().join("symlink.tar.gz").exists());
    }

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

    #[test]
    fn parses_smartctl_ata_and_nvme_json() {
        let ata = r#"{
            "model_name": "ST4000VN008",
            "serial_number": "ZGY123",
            "smart_support": { "available": true, "enabled": true },
            "smart_status": { "passed": true },
            "temperature": { "current": 36 },
            "power_on_time": { "hours": 12450 },
            "ata_smart_attributes": {
                "table": [
                    { "id": 5, "raw": { "value": 0 } },
                    { "id": 197, "raw": { "value": 2 } },
                    { "id": 198, "raw": { "value": 0 } }
                ]
            }
        }"#;
        let info = parse_smartctl_json("/dev/sda", ata).unwrap();
        assert_eq!(info.healthy, Some(true));
        assert_eq!(info.temperature_c, Some(36));
        assert_eq!(info.power_on_hours, Some(12450));
        assert_eq!(info.reallocated_sectors, Some(0));
        assert_eq!(info.pending_sectors, Some(2));
        assert_eq!(info.uncorrectable_sectors, Some(0));
    }

    #[test]
    fn data_archive_applies_and_records_exclusions() {
        use std::io::Read;

        let source = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir_in("/dev/shm").unwrap();
        let data = source.path().join("DATA");
        std::fs::create_dir_all(data.join("AppData/vault/Cache")).unwrap();
        std::fs::create_dir_all(data.join("Media/Movies")).unwrap();
        std::fs::create_dir_all(data.join("Downloads/ISO")).unwrap();
        std::fs::write(data.join("AppData/vault/db.sqlite"), b"keep-db").unwrap();
        std::fs::write(data.join("AppData/vault/Cache/blob.bin"), b"skip-cache").unwrap();
        std::fs::write(data.join("Media/Movies/film.mkv"), b"skip-media").unwrap();
        std::fs::write(data.join("Downloads/ISO/ubuntu.iso"), b"skip-iso").unwrap();
        std::fs::write(data.join("Downloads/notes.txt"), b"keep-notes").unwrap();
        std::fs::write(data.join("Downloads/temp.iso"), b"skip-wildcard-iso").unwrap();

        let excludes = vec![
            "Media/".to_string(),
            "Downloads/ISO".to_string(),
            "AppData/*/Cache".to_string(),
            "*.iso".to_string(),
        ];
        let info =
            create_data_archive_with_excludes(&data, output.path(), "excluded.tar.gz", &excludes)
                .unwrap();
        assert_eq!(info.entries, 2);

        let archive = std::fs::File::open(&info.path).unwrap();
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        let mut names = Vec::new();
        let mut manifest = None;
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().to_string();
            if name == "manifest-data.json" {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                manifest = Some(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap());
            } else {
                names.push(name);
            }
        }
        names.sort();
        assert_eq!(
            names,
            vec![
                "DATA/AppData/vault/db.sqlite".to_string(),
                "DATA/Downloads/notes.txt".to_string(),
            ]
        );
        let manifest = manifest.unwrap();
        assert_eq!(
            manifest["excludes"],
            serde_json::json!(["Media", "Downloads/ISO", "AppData/*/Cache", "*.iso"])
        );

        assert!(create_data_archive_with_excludes(
            &data,
            output.path(),
            "bad-exclude.tar.gz",
            &["../etc".to_string()],
        )
        .is_err());
    }
}
